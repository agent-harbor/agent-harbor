// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable database-restore barrier —
//! `specs/Durable-Execution-State-and-HA.md` § 3, "The barrier row and its
//! lifecycle", plan milestone M20 of
//! `milestones/Durable-Execution-State-and-HA.milestones.org`.
//!
//! Restoring the database to an earlier point while cloud resources keep
//! running leaves resources the restored database does not know, which a
//! reaper would delete. So destructive reconciliation stops cluster-wide until
//! the restore is reconciled and an operator approves:
//!
//! - **Raise** ([`RestoreBarrierStore::raise`]): the restore tooling writes a
//!   row, closed, before any replica serves.
//! - **Closed** while any row has no approval
//!   ([`RestoreBarrierStore::is_closed_on`]): every destructive worker reads
//!   it in the same transaction as its claim.
//! - **Progress** ([`RestoreBarrierStore::record_inventory`]): the
//!   reconciler's singleton holder records each account's inventory, or its
//!   deferral with the reason; when every account is inventoried or excluded
//!   it marks the row reconciled ([`RestoreBarrierStore::mark_reconciled`]).
//! - **Exclude** ([`RestoreBarrierStore::exclude`]): the operator records an
//!   account the reconciler cannot inventory, and that holds nothing of the
//!   deployment, as excluded; it then counts toward reconciled.
//! - **Approve** ([`RestoreBarrierStore::approve`]): refused until the row is
//!   reconciled; records the operator and advances `deletion_enabled`.
//!
//! `inventory_progress` is one JSON text the reconciler and the operator both
//! write, so every write is a compare-and-set on the text it read: a
//! reconciler pass and an exclusion never overwrite each other.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::{portable, portable_conn};

/// How many times a progress write re-reads, merges its own account's entry
/// and retries after losing a compare-and-set to a concurrent writer, before
/// it reports the conflict. The writers are the reconciler's singleton holder
/// and an operator, so a loss is rare; the bound only stops a livelock.
const PROGRESS_WRITE_ATTEMPTS: u32 = 16;

/// The pause after the `attempt`-th lost compare-and-set: 1, 2, 4 … 32 ms,
/// so racing writers stop colliding in lockstep.
async fn progress_write_backoff(attempt: u32) {
    tokio::time::sleep(std::time::Duration::from_millis(1 << attempt.min(5))).await;
}

/// One account/region's state under a restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum InventoryProgress {
    /// The account was inventoried.
    Inventoried {
        /// When (database time).
        at: String,
    },
    /// The account could not be inventoried on the last pass.
    Deferred {
        /// When (database time).
        at: String,
        /// Why, as the provider adapter reported it.
        reason: String,
    },
    /// An operator excluded the account ([`RestoreBarrierStore::exclude`]).
    Excluded {
        /// When (database time).
        at: String,
        /// The operator.
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

impl InventoryProgress {
    /// Whether the account lets the restore be reconciled: inventoried, or
    /// excluded by an operator. A deferred account holds it unreconciled.
    pub fn counts_toward_reconciled(&self) -> bool {
        matches!(self, Self::Inventoried { .. } | Self::Excluded { .. })
    }

    /// When this state was recorded.
    pub fn at(&self) -> &str {
        match self {
            Self::Inventoried { at } | Self::Deferred { at, .. } | Self::Excluded { at, .. } => at,
        }
    }
}

/// What the reconciler found for one account this pass
/// ([`RestoreBarrierStore::record_inventory`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryOutcome<'a> {
    Inventoried,
    Deferred { reason: &'a str },
}

/// What [`RestoreBarrierStore::exclude`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exclusion {
    /// The account is now excluded.
    Excluded,
    /// It was excluded already; nothing changed.
    AlreadyExcluded,
    /// It was inventoried; nothing changed.
    AlreadyInventoried,
    /// No closed row has this restore id; nothing changed.
    NotClosed,
    /// The row is approved; nothing changed.
    Approved,
    /// The reconciler has not recorded this account on the row; nothing
    /// changed.
    UnknownAccount,
}

/// One restore's barrier row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreBarrier {
    pub restore_id: String,
    pub restored_horizon: String,
    pub raised_at: String,
    /// By account/region (the orchestrator id).
    pub inventory_progress: BTreeMap<String, InventoryProgress>,
    pub reconciled_at: Option<String>,
    pub approved_by: Option<String>,
    pub approval_note: Option<String>,
    pub approved_at: Option<String>,
    pub deletion_enabled: i64,
}

impl RestoreBarrier {
    /// Whether this row holds the barrier closed.
    pub fn is_open_row(&self) -> bool {
        self.approved_at.is_some()
    }
}

/// What [`RestoreBarrierStore::raise`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Raise {
    /// The row was written, closed.
    Raised,
    /// The same restore was already raised at the same horizon; nothing
    /// changed (the restore hook may run again after a failure).
    AlreadyRaised,
    /// The same restore was raised at another horizon; nothing changed.
    HorizonMismatch { recorded: String },
    /// Another restore is still closed; nothing changed.
    AnotherOpen { restore_id: String },
}

/// What [`RestoreBarrierStore::approve`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    /// Approved: `deletion_enabled` advanced to the carried generation.
    Approved { deletion_enabled: i64 },
    /// No such restore.
    Unknown,
    /// Already approved; nothing changed.
    AlreadyApproved,
    /// The restore is not reconciled yet; nothing changed.
    NotReconciled,
}

/// The `restore_barriers` table.
#[derive(Clone)]
pub struct RestoreBarrierStore {
    pool: AnyPool,
}

// Read-routing policy (§4): a barrier read off a lagging standby could let a
// worker delete while a restore is open. Strong reads only.
impl crate::connection::RoutedReads for RestoreBarrierStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

const COLUMNS: &str = "restore_id, restored_horizon, raised_at, inventory_progress, reconciled_at, \
                       approved_by, approval_note, approved_at, deletion_enabled";

/// `restore_id`'s `inventory_progress` text, parsed. Text that does not parse
/// is corruption of the restore's durable record (an exclusion carries who
/// excluded the account and why), so it is an error, read or write: an empty
/// map in its place would show nothing deferred, and a compare-and-set
/// would then write it back holding only one account, erasing the record.
fn parse_progress(
    restore_id: &str,
    text: &str,
) -> crate::Result<BTreeMap<String, InventoryProgress>> {
    serde_json::from_str(text).map_err(|error| {
        crate::Error::Generic(format!(
            "restore {restore_id}: inventory_progress is unreadable ({error}); refusing to \
             read or rewrite it"
        ))
    })
}

fn row_to_barrier(row: &sqlx::any::AnyRow) -> crate::Result<RestoreBarrier> {
    let restore_id: String = row.try_get("restore_id")?;
    let progress: String = row.try_get("inventory_progress")?;
    Ok(RestoreBarrier {
        inventory_progress: parse_progress(&restore_id, &progress)?,
        restore_id,
        restored_horizon: row.try_get("restored_horizon")?,
        raised_at: row.try_get("raised_at")?,
        reconciled_at: row.try_get("reconciled_at")?,
        approved_by: row.try_get("approved_by")?,
        approval_note: row.try_get("approval_note")?,
        approved_at: row.try_get("approved_at")?,
        deletion_enabled: row.try_get("deletion_enabled")?,
    })
}

impl RestoreBarrierStore {
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Whether the barrier is closed, read on the caller's transaction so a
    /// destructive worker sees it in the same transaction as its claim.
    pub async fn is_closed_on(conn: &mut sqlx::AnyConnection) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "SELECT 1 AS closed FROM restore_barriers WHERE approved_at IS NULL LIMIT 1",
        );
        Ok(sqlx::query(&sql).fetch_optional(&mut *conn).await?.is_some())
    }

    /// [`Self::is_closed_on`] on a connection of its own.
    pub async fn is_closed(&self) -> crate::Result<bool> {
        let mut conn = self.pool.acquire().await?;
        Self::is_closed_on(conn.as_mut()).await
    }

    /// Write `restore_id`'s row, closed, at `horizon`.
    pub async fn raise(&self, restore_id: &str, horizon: &str) -> crate::Result<Raise> {
        let mut tx = self.pool.begin().await?;
        // The same restore again (the hook rerun after a failure): a no-op at
        // the same horizon, refused at another.
        let same_sql = portable_conn(
            tx.as_mut(),
            "SELECT restored_horizon FROM restore_barriers WHERE restore_id = ?",
        );
        if let Some(row) =
            sqlx::query(&same_sql).bind(restore_id).fetch_optional(tx.as_mut()).await?
        {
            let recorded: String = row.try_get("restored_horizon")?;
            tx.rollback().await?;
            return Ok(if recorded == horizon {
                Raise::AlreadyRaised
            } else {
                Raise::HorizonMismatch { recorded }
            });
        }
        let open_sql = portable_conn(
            tx.as_mut(),
            "SELECT restore_id FROM restore_barriers WHERE approved_at IS NULL LIMIT 1",
        );
        if let Some(row) = sqlx::query(&open_sql).fetch_optional(tx.as_mut()).await? {
            let other: String = row.try_get("restore_id")?;
            tx.rollback().await?;
            return Ok(Raise::AnotherOpen { restore_id: other });
        }
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let insert = portable_conn(
            tx.as_mut(),
            "INSERT INTO restore_barriers (restore_id, restored_horizon, raised_at) \
             VALUES (?, ?, ?)",
        );
        sqlx::query(&insert)
            .bind(restore_id)
            .bind(horizon)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(Raise::Raised)
    }

    /// Every barrier row, oldest first.
    pub async fn list(&self) -> crate::Result<Vec<RestoreBarrier>> {
        let sql = portable(
            &self.pool,
            &format!("SELECT {COLUMNS} FROM restore_barriers ORDER BY raised_at, restore_id"),
        )
        .await?;
        sqlx::query(&sql)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(row_to_barrier)
            .collect()
    }

    /// The closed rows, oldest first: the restores the reconciler is working
    /// through.
    pub async fn closed(&self) -> crate::Result<Vec<RestoreBarrier>> {
        Ok(self.list().await?.into_iter().filter(|row| !row.is_open_row()).collect())
    }

    /// `restore_id`'s progress text and whether the row is approved, or
    /// `None` when there is no such row.
    async fn progress_text(&self, restore_id: &str) -> crate::Result<Option<(String, bool)>> {
        let sql = portable(
            &self.pool,
            "SELECT inventory_progress, approved_at FROM restore_barriers WHERE restore_id = ?",
        )
        .await?;
        let Some(row) = sqlx::query(&sql).bind(restore_id).fetch_optional(&self.pool).await? else {
            return Ok(None);
        };
        let approved: Option<String> = row.try_get("approved_at")?;
        Ok(Some((
            row.try_get("inventory_progress")?,
            approved.is_some(),
        )))
    }

    /// Replace `restore_id`'s progress text `old` with `progress`, only while
    /// the row is closed and still holds `old`. `false` when it lost the race.
    async fn swap_progress(
        &self,
        restore_id: &str,
        old: &str,
        progress: &BTreeMap<String, InventoryProgress>,
    ) -> crate::Result<bool> {
        let json = serde_json::to_string(progress)?;
        let sql = portable(
            &self.pool,
            "UPDATE restore_barriers SET inventory_progress = ? \
              WHERE restore_id = ? AND approved_at IS NULL AND inventory_progress = ?",
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(&json)
            .bind(restore_id)
            .bind(old)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }

    /// Record `account`'s outcome this pass under every closed restore. An
    /// account an operator excluded stays excluded.
    pub async fn record_inventory(
        &self,
        account: &str,
        outcome: InventoryOutcome<'_>,
    ) -> crate::Result<()> {
        let now = db_now(&self.pool).await?;
        for barrier in self.closed().await? {
            let mut recorded = false;
            for attempt in 0..PROGRESS_WRITE_ATTEMPTS {
                let Some((text, approved)) = self.progress_text(&barrier.restore_id).await? else {
                    recorded = true;
                    break;
                };
                let mut progress = parse_progress(&barrier.restore_id, &text)?;
                if approved
                    || matches!(
                        progress.get(account),
                        Some(InventoryProgress::Excluded { .. })
                    )
                {
                    recorded = true;
                    break;
                }
                let state = match outcome {
                    InventoryOutcome::Inventoried => {
                        InventoryProgress::Inventoried { at: now.clone() }
                    }
                    InventoryOutcome::Deferred { reason } => InventoryProgress::Deferred {
                        at: now.clone(),
                        reason: reason.to_string(),
                    },
                };
                progress.insert(account.to_string(), state);
                if self.swap_progress(&barrier.restore_id, &text, &progress).await? {
                    recorded = true;
                    break;
                }
                progress_write_backoff(attempt).await;
            }
            if !recorded {
                return Err(crate::Error::Conflict(format!(
                    "restore {}: the inventory progress kept changing while account {account} \
                     was recorded",
                    barrier.restore_id
                )));
            }
        }
        Ok(())
    }

    /// The operator's exclusion of `account` from `restore_id`'s
    /// reconciliation: only on the closed row, and only for an account the
    /// reconciler recorded there.
    pub async fn exclude(
        &self,
        restore_id: &str,
        account: &str,
        operator: &str,
        note: Option<&str>,
    ) -> crate::Result<Exclusion> {
        for attempt in 0..PROGRESS_WRITE_ATTEMPTS {
            let Some((text, approved)) = self.progress_text(restore_id).await? else {
                return Ok(Exclusion::NotClosed);
            };
            if approved {
                return Ok(Exclusion::Approved);
            }
            let mut progress = parse_progress(restore_id, &text)?;
            match progress.get(account) {
                None => return Ok(Exclusion::UnknownAccount),
                Some(InventoryProgress::Inventoried { .. }) => {
                    return Ok(Exclusion::AlreadyInventoried);
                }
                Some(InventoryProgress::Excluded { .. }) => return Ok(Exclusion::AlreadyExcluded),
                Some(InventoryProgress::Deferred { .. }) => {}
            }
            progress.insert(
                account.to_string(),
                InventoryProgress::Excluded {
                    at: db_now(&self.pool).await?,
                    by: operator.to_string(),
                    note: note.map(str::to_string),
                },
            );
            if self.swap_progress(restore_id, &text, &progress).await? {
                return Ok(Exclusion::Excluded);
            }
            progress_write_backoff(attempt).await;
        }
        Err(crate::Error::Conflict(format!(
            "restore {restore_id}: the inventory progress kept changing while account {account} \
             was excluded; run the command again"
        )))
    }

    /// Mark every closed restore reconciled whose progress has every one of
    /// `accounts` inventoried or excluded; returns the restore ids it marked.
    pub async fn mark_reconciled(&self, accounts: &[String]) -> crate::Result<Vec<String>> {
        let now = db_now(&self.pool).await?;
        let mut marked = Vec::new();
        for barrier in self.closed().await? {
            if barrier.reconciled_at.is_some() {
                continue;
            }
            let complete = accounts.iter().all(|account| {
                barrier
                    .inventory_progress
                    .get(account)
                    .is_some_and(InventoryProgress::counts_toward_reconciled)
            });
            if !complete {
                continue;
            }
            let sql = portable(
                &self.pool,
                "UPDATE restore_barriers SET reconciled_at = ? \
                  WHERE restore_id = ? AND approved_at IS NULL AND reconciled_at IS NULL",
            )
            .await?;
            sqlx::query(&sql)
                .bind(&now)
                .bind(&barrier.restore_id)
                .execute(&self.pool)
                .await?;
            marked.push(barrier.restore_id);
        }
        Ok(marked)
    }

    /// The operator's approval of `restore_id` (the runbook's step 5): only
    /// for a closed, reconciled row; sets the approval and advances
    /// `deletion_enabled` in one transaction.
    pub async fn approve(
        &self,
        restore_id: &str,
        operator: &str,
        note: Option<&str>,
    ) -> crate::Result<Approval> {
        let mut tx = self.pool.begin().await?;
        let select = portable_conn(
            tx.as_mut(),
            &format!("SELECT {COLUMNS} FROM restore_barriers WHERE restore_id = ?"),
        );
        let Some(row) = sqlx::query(&select).bind(restore_id).fetch_optional(tx.as_mut()).await?
        else {
            tx.rollback().await?;
            return Ok(Approval::Unknown);
        };
        let barrier = row_to_barrier(&row)?;
        if barrier.approved_at.is_some() {
            tx.rollback().await?;
            return Ok(Approval::AlreadyApproved);
        }
        if barrier.reconciled_at.is_none() {
            tx.rollback().await?;
            return Ok(Approval::NotReconciled);
        }
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let generation = barrier.deletion_enabled + 1;
        let update = portable_conn(
            tx.as_mut(),
            "UPDATE restore_barriers \
                SET approved_by = ?, approval_note = ?, approved_at = ?, deletion_enabled = ? \
              WHERE restore_id = ? AND approved_at IS NULL",
        );
        sqlx::query(&update)
            .bind(operator)
            .bind(note)
            .bind(&now)
            .bind(generation)
            .bind(restore_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(Approval::Approved {
            deletion_enabled: generation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    async fn store() -> (Database, RestoreBarrierStore) {
        let db = Database::open_in_memory().await.expect("open in-memory database");
        let store = RestoreBarrierStore::new(db.pool());
        (db, store)
    }

    /// Fails if the barrier is not closed from raise to approval, if a second
    /// restore can be raised over an open one, or if approval opens an
    /// unreconciled restore.
    #[tokio::test]
    async fn the_barrier_is_closed_from_raise_until_a_reconciled_restore_is_approved() {
        let (_db, store) = store().await;
        assert!(!store.is_closed().await.unwrap(), "no row: open");

        assert_eq!(
            store.raise("r1", "2026-12-01T00:00:00Z").await.unwrap(),
            Raise::Raised
        );
        assert_eq!(
            store.raise("r1", "2026-12-01T00:00:00Z").await.unwrap(),
            Raise::AlreadyRaised
        );
        assert_eq!(
            store.raise("r1", "latest").await.unwrap(),
            Raise::HorizonMismatch {
                recorded: "2026-12-01T00:00:00Z".to_string()
            }
        );
        assert_eq!(
            store.raise("r2", "2026-12-02T00:00:00Z").await.unwrap(),
            Raise::AnotherOpen {
                restore_id: "r1".to_string()
            }
        );
        assert!(store.is_closed().await.unwrap());

        assert_eq!(
            store.approve("r1", "ops", None).await.unwrap(),
            Approval::NotReconciled
        );
        assert!(
            store.is_closed().await.unwrap(),
            "a refused approval opens nothing"
        );

        let accounts = vec!["aws-ec2".to_string(), "gcp".to_string()];
        store.record_inventory("aws-ec2", InventoryOutcome::Inventoried).await.unwrap();
        store
            .record_inventory("gcp", InventoryOutcome::Deferred { reason: "timeout" })
            .await
            .unwrap();
        assert!(
            store.mark_reconciled(&accounts).await.unwrap().is_empty(),
            "gcp deferred"
        );
        store.record_inventory("gcp", InventoryOutcome::Inventoried).await.unwrap();
        assert_eq!(
            store.mark_reconciled(&accounts).await.unwrap(),
            vec!["r1".to_string()]
        );

        assert_eq!(
            store.approve("r1", "ops", Some("unknown set reviewed")).await.unwrap(),
            Approval::Approved {
                deletion_enabled: 1
            }
        );
        assert!(!store.is_closed().await.unwrap(), "approved: open");
        assert_eq!(
            store.approve("r1", "ops", None).await.unwrap(),
            Approval::AlreadyApproved
        );
        assert_eq!(
            store.approve("r9", "ops", None).await.unwrap(),
            Approval::Unknown
        );
        let rows = store.list().await.unwrap();
        assert_eq!(rows[0].approved_by.as_deref(), Some("ops"));
        assert_eq!(
            rows[0].approval_note.as_deref(),
            Some("unknown set reviewed")
        );
    }

    /// Fails if an account the reconciler cannot inventory can be got past
    /// without an operator, if the operator's exclusion does not count toward
    /// reconciled (so approval stays refused), if a later deferral undoes the
    /// exclusion, or if an exclusion is accepted where it is refused: another
    /// restore id, an account the reconciler never recorded, an approved row.
    #[tokio::test]
    async fn an_excluded_account_lets_the_restore_be_reconciled_and_approved() {
        let (_db, store) = store().await;
        store.raise("r1", "latest").await.unwrap();
        let accounts = vec!["aws-ec2".to_string(), "nomad-job".to_string()];
        let refused = "connection refused at http://127.0.0.1:4646";
        store.record_inventory("aws-ec2", InventoryOutcome::Inventoried).await.unwrap();
        store
            .record_inventory("nomad-job", InventoryOutcome::Deferred { reason: refused })
            .await
            .unwrap();
        assert!(store.mark_reconciled(&accounts).await.unwrap().is_empty());
        assert_eq!(
            store.approve("r1", "ops", None).await.unwrap(),
            Approval::NotReconciled,
            "a deferred account holds approval back"
        );
        let progress = &store.list().await.unwrap()[0].inventory_progress;
        assert!(
            matches!(&progress["nomad-job"], InventoryProgress::Deferred { reason, .. } if reason == refused),
            "the deferral's reason is recorded: {progress:?}"
        );

        assert_eq!(
            store.exclude("r9", "nomad-job", "ops", None).await.unwrap(),
            Exclusion::NotClosed
        );
        assert_eq!(
            store.exclude("r1", "gcp-compute", "ops", None).await.unwrap(),
            Exclusion::UnknownAccount
        );
        assert_eq!(
            store.exclude("r1", "aws-ec2", "ops", None).await.unwrap(),
            Exclusion::AlreadyInventoried
        );
        assert_eq!(
            store.exclude("r1", "nomad-job", "ops", Some("no Nomad here")).await.unwrap(),
            Exclusion::Excluded
        );
        assert_eq!(
            store.exclude("r1", "nomad-job", "ops", None).await.unwrap(),
            Exclusion::AlreadyExcluded
        );
        // The reconciler's next pass defers it again; it stays excluded.
        store
            .record_inventory("nomad-job", InventoryOutcome::Deferred { reason: refused })
            .await
            .unwrap();
        let progress = &store.list().await.unwrap()[0].inventory_progress;
        assert!(
            matches!(
                &progress["nomad-job"],
                InventoryProgress::Excluded { by, note: Some(note), .. }
                    if by == "ops" && note == "no Nomad here"
            ),
            "{progress:?}"
        );

        assert_eq!(
            store.mark_reconciled(&accounts).await.unwrap(),
            vec!["r1".to_string()]
        );
        assert_eq!(
            store.approve("r1", "ops", None).await.unwrap(),
            Approval::Approved {
                deletion_enabled: 1
            }
        );
        assert_eq!(
            store.exclude("r1", "nomad-job", "ops", None).await.unwrap(),
            Exclusion::Approved
        );
    }

    /// Fails if a write to `inventory_progress` that loses the
    /// compare-and-set is dropped instead of merged and retried: an exclusion
    /// races reconciler writes on the same row (ten other accounts
    /// inventoried, the excluded account deferred again), and afterwards
    /// every write is there exactly once and the exclusion stands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn racing_progress_writes_each_land_once_and_the_exclusion_wins() {
        let (_db, store) = store().await;
        store.raise("r1", "latest").await.unwrap();
        store
            .record_inventory(
                "nomad-job",
                InventoryOutcome::Deferred { reason: "refused" },
            )
            .await
            .unwrap();
        let accounts: Vec<String> = (0..10).map(|i| format!("account-{i}")).collect();
        let mut writers = tokio::task::JoinSet::new();
        for account in accounts.clone() {
            let inventories = store.clone();
            writers.spawn(async move {
                inventories.record_inventory(&account, InventoryOutcome::Inventoried).await
            });
            let store = store.clone();
            writers.spawn(async move {
                store
                    .record_inventory(
                        "nomad-job",
                        InventoryOutcome::Deferred { reason: "refused" },
                    )
                    .await
            });
        }
        let excluder = {
            let store = store.clone();
            tokio::spawn(async move { store.exclude("r1", "nomad-job", "ops", None).await })
        };
        while let Some(result) = writers.join_next().await {
            result.expect("writer task").expect("a progress write is never dropped");
        }
        assert_eq!(excluder.await.unwrap().unwrap(), Exclusion::Excluded);

        let progress = &store.list().await.unwrap()[0].inventory_progress;
        assert_eq!(progress.len(), accounts.len() + 1, "{progress:?}");
        for account in &accounts {
            assert!(
                matches!(progress[account], InventoryProgress::Inventoried { .. }),
                "{account}: {progress:?}"
            );
        }
        assert!(
            matches!(progress["nomad-job"], InventoryProgress::Excluded { .. }),
            "the exclusion wins over the deferrals around it: {progress:?}"
        );
    }

    /// Fails if unreadable `inventory_progress` text is taken for an empty
    /// map: a reconciler write or an exclusion would then replace the text
    /// with a map of one account, erasing the recorded exclusions. Each must
    /// return an error and leave the text as it was, and so must reading the
    /// row.
    #[tokio::test]
    async fn unreadable_progress_is_an_error_and_is_left_as_it_was() {
        let (db, store) = store().await;
        store.raise("r1", "latest").await.unwrap();
        let corrupt = "{\"nomad-job\": {\"state\": \"excluded\", \"by\": \"ops\"";
        sqlx::query("UPDATE restore_barriers SET inventory_progress = ? WHERE restore_id = 'r1'")
            .bind(corrupt)
            .execute(db.pool())
            .await
            .unwrap();
        let text = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT inventory_progress FROM restore_barriers WHERE restore_id = 'r1'",
            )
            .fetch_one(db.pool())
            .await
            .unwrap()
        };

        assert!(
            store.record_inventory("aws-ec2", InventoryOutcome::Inventoried).await.is_err(),
            "a reconciler write over unreadable progress fails"
        );
        assert_eq!(text().await, corrupt, "and leaves the text as it was");
        assert!(
            store.exclude("r1", "nomad-job", "ops", None).await.is_err(),
            "an exclusion over unreadable progress fails"
        );
        assert_eq!(text().await, corrupt, "and leaves the text as it was");
        assert!(store.list().await.is_err(), "reading the row fails too");
        assert!(
            store.is_closed().await.unwrap(),
            "and the barrier stays closed"
        );
    }
}
