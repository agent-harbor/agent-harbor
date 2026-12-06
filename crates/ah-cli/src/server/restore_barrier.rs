// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server restore-barrier`: the durable database-restore barrier of a hub
//! on PostgreSQL (`specs/CLI/server.md` § "ah server restore-barrier";
//! `specs/Durable-Execution-State-and-HA.md` § 3, "The barrier row and its
//! lifecycle"; plan milestone M20).
//!
//! - `raise` is the restore hook's command: the database manager runs it on
//!   the restored, promoted database before the node takes the leader key, as
//!   `<command> --restore-id <ID> --horizon <TIME|latest>`. It applies the
//!   hub's migrations first (opening the hub database does), so a backup from
//!   before the barrier table is raised too, then writes the row closed. The
//!   time is the restore's recovery target as given, read by PostgreSQL.
//! - `status` reports the rows; exit 4 while the barrier is closed. For an
//!   operator or a script after the restore, never inside the hook.
//! - `approve` is the operator's step 5, refused until the restore is
//!   reconciled.

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use tracing::{info, warn};

use ah_local_db::RestoreBarrierStore;

/// The command's output on stdout (`specs/Logging-Guidelines.md`: no
/// `println!`). A write that fails (a closed pipe) is not this command's
/// failure.
macro_rules! out {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}
use ah_local_db::restore_barriers::{Approval, Raise};

/// Exit status of a refusal (`raise` over another restore or at another
/// horizon; `approve` of a row that is not closed and reconciled).
pub const REFUSED_EXIT: i32 = 3;
/// Exit status of `status` while the barrier is closed.
pub const CLOSED_EXIT: i32 = 4;

/// A `restore-barrier` outcome that ends the process with a specific status
/// (`main` maps it; the message is printed on stderr).
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct RestoreBarrierExit {
    pub code: i32,
    pub message: String,
}

#[derive(Args, Debug, Clone)]
pub struct RestoreBarrierArgs {
    #[command(subcommand)]
    command: RestoreBarrierCommand,
}

#[derive(Subcommand, Debug, Clone)]
enum RestoreBarrierCommand {
    /// Write the barrier row of a restore, closed (the restore hook's command).
    Raise {
        /// The restore's id (the hook passes a UUID).
        #[arg(long)]
        restore_id: String,
        /// The point in time the database was restored to, as the restore's
        /// recovery target names it (RFC 3339 or PostgreSQL's form, such as
        /// `2026-12-01 10:15:00+00`), or `latest` when every archived change
        /// was replayed.
        #[arg(long)]
        horizon: String,
        #[arg(long)]
        json: bool,
    },
    /// The barrier's rows; exit 4 while the barrier is closed.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// The operator's approval of a reconciled restore (runbook step 5).
    Approve {
        #[arg(long)]
        restore_id: String,
        /// Who approves; recorded with the approval.
        #[arg(long)]
        operator: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

/// The horizon as the row records it: `latest`, or the point in time in UTC
/// RFC 3339 with microseconds. The width is fixed so rows compare as text
/// (the reconciler takes the earliest).
///
/// PostgreSQL reads the value, with the `timestamptz` input rules of the
/// restore's `recovery_target_time`, because the restore hook passes the
/// target verbatim and an operator writes it in PostgreSQL's form
/// (`2026-12-01 10:15:00+00`; <https://www.postgresql.org/docs/17/datatype-datetime.html#DATATYPE-DATETIME-INPUT>).
/// Reading it ourselves, with RFC 3339 only, failed every such restore closed.
async fn normalize_horizon(pool: &sqlx::AnyPool, horizon: &str) -> Result<String> {
    if horizon == "latest" {
        return Ok(horizon.to_string());
    }
    let micros: i64 = sqlx::query_scalar(
        "SELECT CAST(EXTRACT(EPOCH FROM CAST($1 AS timestamptz)) * 1000000 AS bigint)",
    )
    .bind(horizon)
    .fetch_one(pool)
    .await
    .with_context(|| {
        format!("--horizon {horizon:?} is neither `latest` nor a point in time PostgreSQL reads")
    })?;
    let at = chrono::DateTime::from_timestamp_micros(micros)
        .with_context(|| format!("--horizon {horizon:?} is out of range"))?;
    Ok(at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
}

impl RestoreBarrierArgs {
    pub async fn run(&self) -> Result<()> {
        let hub = crate::daemon::hub_database::HubDatabase::from_process_env(
            ah_server::recorder::default_daemon_db_path(),
        )
        .context("resolving the hub database")?;
        if !hub.is_single_owner_postgres() {
            anyhow::bail!(
                "the restore barrier needs the hub's database in PostgreSQL ({}): a single node \
                 restores from its own backup with no replicas to hold back",
                crate::daemon::hub_database::HUB_POSTGRES_URL_ENV,
            );
        }
        // Opening the hub database applies its migrations, the same ones a
        // server start applies: a backup older than the barrier table gets it.
        let db = hub
            .open()
            .await
            .with_context(|| format!("opening the hub database {}", hub.redacted_url()))?;
        let store = RestoreBarrierStore::new(db.pool());
        match &self.command {
            RestoreBarrierCommand::Raise {
                restore_id,
                horizon,
                json,
            } => {
                let given = horizon;
                let horizon = &normalize_horizon(db.pool(), given).await?;
                match store.raise(restore_id, horizon).await? {
                    Raise::Raised => {
                        info!(restore_id, horizon, "restore barrier raised");
                        print_outcome(*json, "raised", restore_id);
                        Ok(())
                    }
                    Raise::AlreadyRaised => {
                        print_outcome(*json, "already-raised", restore_id);
                        Ok(())
                    }
                    Raise::HorizonMismatch { recorded } => Err(RestoreBarrierExit {
                        code: REFUSED_EXIT,
                        message: format!(
                            "restore {restore_id} was raised at horizon {recorded}, not {given} \
                             ({horizon}); nothing changed"
                        ),
                    }
                    .into()),
                    Raise::AnotherOpen { restore_id: open } => Err(RestoreBarrierExit {
                        code: REFUSED_EXIT,
                        message: format!(
                            "restore {open} still holds the barrier closed; approve it before \
                             raising {restore_id}"
                        ),
                    }
                    .into()),
                }
            }
            RestoreBarrierCommand::Status { json } => {
                let rows = store.list().await?;
                let closed = rows.iter().any(|row| !row.is_open_row());
                if *json {
                    out!("{}", serde_json::to_string_pretty(&rows)?);
                } else if rows.is_empty() {
                    out!("restore barrier: open (no restore recorded)");
                } else {
                    for row in &rows {
                        let inventoried = row
                            .inventory_progress
                            .values()
                            .filter(|progress| progress.inventoried)
                            .count();
                        out!(
                            "{}  horizon {}  inventoried {}/{}  {}  {}",
                            row.restore_id,
                            row.restored_horizon,
                            inventoried,
                            row.inventory_progress.len(),
                            if row.reconciled_at.is_some() {
                                "reconciled"
                            } else {
                                "reconciling"
                            },
                            match (&row.approved_by, &row.approved_at) {
                                (Some(by), Some(at)) => format!("approved by {by} at {at}"),
                                _ => "not approved".to_string(),
                            }
                        );
                    }
                }
                if closed {
                    return Err(RestoreBarrierExit {
                        code: CLOSED_EXIT,
                        message: "the restore barrier is closed".to_string(),
                    }
                    .into());
                }
                Ok(())
            }
            RestoreBarrierCommand::Approve {
                restore_id,
                operator,
                note,
                json,
            } => match store.approve(restore_id, operator, note.as_deref()).await? {
                Approval::Approved { deletion_enabled } => {
                    // The audit record of the runbook's step 5.
                    warn!(
                        target: "ah_audit",
                        event = "restore_barrier_approved",
                        restore_id,
                        operator,
                        note = note.as_deref().unwrap_or_default(),
                        deletion_enabled,
                        "restore approved; destructive reconciliation resumes"
                    );
                    print_outcome(*json, "approved", restore_id);
                    Ok(())
                }
                refusal => Err(RestoreBarrierExit {
                    code: REFUSED_EXIT,
                    message: match refusal {
                        Approval::Unknown => format!("no restore {restore_id} is recorded"),
                        Approval::AlreadyApproved => {
                            format!("restore {restore_id} is already approved")
                        }
                        _ => format!(
                            "restore {restore_id} is not reconciled yet: every provider account \
                             must be inventoried first (see `ah server restore-barrier status`)"
                        ),
                    },
                }
                .into()),
            },
        }
    }
}

fn print_outcome(json: bool, outcome: &str, restore_id: &str) {
    if json {
        out!(
            "{}",
            serde_json::json!({ "outcome": outcome, "restoreId": restore_id })
        );
    } else {
        out!("restore barrier {outcome}: {restore_id}");
    }
}
