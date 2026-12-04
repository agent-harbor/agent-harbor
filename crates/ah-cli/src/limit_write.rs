// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account-limit observations that `ah` commands record, written through the
//! daemon (RA-M1b S4c).
//!
//! `ah credentials usage refresh` and `ah credentials verify` read an
//! account's limit windows from a provider and record them in
//! `daemon.sqlite`. While a daemon runs it owns that file, so the observations
//! ride the same `SessionWrite` control request as the registry's writes and
//! the proxy ledger's, as a payload with a `limit_write_version` field; the
//! daemon records them through its own notifying store, so the dashboard's
//! stream sees them without a watcher. [`record_observations`] writes the file
//! itself only when no daemon performs the write (none runs, an old one that
//! cannot decode the payload, one for another database), as every other route
//! does.

use std::path::{Path, PathBuf};

use ah_account_limits::WindowObservation;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::session_write::{Exchange, SessionWriteRoute};

/// The protocol version of [`LimitWriteRequest`].
pub const LIMIT_WRITE_PROTOCOL_VERSION: u32 = 1;

/// How long a command waits for the daemon to record its observations.
const LIMIT_WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// Observations to record, as the daemon receives them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitWriteRequest {
    /// [`LIMIT_WRITE_PROTOCOL_VERSION`]; also what tells this payload from a
    /// registry write or a ledger write.
    pub limit_write_version: u32,
    /// The database the command means. The daemon records only into the file
    /// it owns.
    pub database: PathBuf,
    pub org_id: String,
    pub observations: Vec<WindowObservation>,
}

/// What the daemon answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LimitWriteReply {
    Done,
    /// Recording failed, or the control socket's gate refused the request; the
    /// text. The same shape as the registry's `Failed`, so a gate refusal is
    /// one answer for every kind of write: not performed, not to be written
    /// directly.
    Failed {
        message: String,
    },
    /// The daemon will not perform this (another database or protocol
    /// version); the command writes the file itself.
    Unsupported {
        message: String,
    },
}

/// Whether `payload` is a [`LimitWriteRequest`]: the daemon's dispatch.
#[must_use]
pub fn is_limit_write_payload(payload: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(payload)
        .ok()
        .is_some_and(|value| value.get("limit_write_version").is_some())
}

/// Record `request`'s observations on `database`, which the caller has checked
/// is the file the daemon owns. The daemon's half. The store notifies the
/// daemon's own subscribers.
pub async fn perform(
    request: &LimitWriteRequest,
    database: &ah_local_db::Database,
) -> LimitWriteReply {
    let store = ah_local_db::AccountLimitStore::for_database(database);
    let now_ms = chrono::Utc::now().timestamp_millis();
    for observation in &request.observations {
        if let Err(error) =
            store.record_observation(&request.org_id, observation, None, now_ms).await
        {
            return LimitWriteReply::Failed {
                message: format!(
                    "record the {} window of {}: {error}",
                    observation.values.window_kind, observation.values.account_id
                ),
            };
        }
    }
    LimitWriteReply::Done
}

/// Record `observations` in the daemon database at `database` for `org_id`:
/// through the daemon while one performs it, otherwise in this process (the
/// file is created and migrated if need be).
///
/// # Errors
///
/// The daemon performed the write and failed it (not retried here: the file
/// is the daemon's), or the direct write failed.
pub async fn record_observations(
    database: &Path,
    org_id: &str,
    observations: &[WindowObservation],
) -> Result<()> {
    record_observations_via(
        &SessionWriteRoute::for_database(database),
        database,
        org_id,
        observations,
    )
    .await
}

/// [`record_observations`] over `route`, so a test can aim it at a daemon it
/// started.
pub async fn record_observations_via(
    route: &SessionWriteRoute,
    database: &Path,
    org_id: &str,
    observations: &[WindowObservation],
) -> Result<()> {
    record_observations_within(
        route,
        database,
        org_id,
        observations,
        HUB_LIMIT_WRITE_DEADLINE,
    )
    .await
}

/// [`record_observations_via`] with the retry deadline on a hub given (tests:
/// shorter).
async fn record_observations_within(
    route: &SessionWriteRoute,
    database: &Path,
    org_id: &str,
    observations: &[WindowObservation],
    hub_deadline: std::time::Duration,
) -> Result<()> {
    if observations.is_empty() {
        return Ok(());
    }
    let payload = serde_json::to_vec(&LimitWriteRequest {
        limit_write_version: LIMIT_WRITE_PROTOCOL_VERSION,
        database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
        org_id: org_id.to_string(),
        observations: observations.to_vec(),
    })
    .context("encode the limit observations")?;
    // FHA-M4: on a hub whose state is in PostgreSQL (or where the marker
    // cannot be used) the file holds none of the observations: the daemon is
    // retried, and the file is never written (`specs/Auto-Daemonization.md`
    // § "Work that runs once per host").
    if let Some(why) = crate::run_sessions::hub_reason(database) {
        return record_on_hub(route, payload, &why, hub_deadline).await;
    }
    match route.exchange(payload, Some(LIMIT_WRITE_DEADLINE)).await {
        Ok(value) => match serde_json::from_value::<LimitWriteReply>(value) {
            Ok(LimitWriteReply::Done) => return Ok(()),
            Ok(LimitWriteReply::Failed { message }) => return Err(anyhow!(message)),
            Ok(LimitWriteReply::Unsupported { message }) => tracing::debug!(
                component = "ah-cli",
                operation = "limit_write",
                "the daemon declined the limit write ({message}); writing it directly"
            ),
            Err(error) => tracing::debug!(
                component = "ah-cli",
                operation = "limit_write",
                "the daemon's answer to the limit write is not one this command reads \
                 ({error}); writing it directly"
            ),
        },
        Err(Exchange::TimedOut(deadline)) => {
            return Err(anyhow!(
                "the daemon did not record the limit observations within {}s: its database is \
                 locked by another writer or is slow; not retried from this process",
                deadline.as_secs()
            ));
        }
        Err(Exchange::Unavailable(unavailable)) => tracing::debug!(
            component = "ah-cli",
            operation = "limit_write",
            "no daemon performs the limit write ({}); writing it directly",
            unavailable.0
        ),
    }
    record_directly(database, org_id, observations).await
}

/// How long a limit write on a hub retries a daemon that does not perform it.
const HUB_LIMIT_WRITE_DEADLINE: std::time::Duration = crate::session_write::SESSION_WRITE_DEADLINE;

/// [`record_observations_via`] on a hub: the daemon, retried with backoff
/// (1 s doubling to 30 s) until `deadline`, and never the file.
async fn record_on_hub(
    route: &SessionWriteRoute,
    payload: Vec<u8>,
    why: &str,
    deadline: std::time::Duration,
) -> Result<()> {
    let started = std::time::Instant::now();
    let mut pause = std::time::Duration::from_secs(1);
    let mut said = false;
    loop {
        match route.exchange(payload.clone(), Some(LIMIT_WRITE_DEADLINE)).await {
            Ok(value) => match serde_json::from_value::<LimitWriteReply>(value) {
                Ok(LimitWriteReply::Done) => return Ok(()),
                Ok(LimitWriteReply::Failed { message }) => return Err(anyhow!(message)),
                Ok(LimitWriteReply::Unsupported { .. }) | Err(_) => {}
            },
            Err(Exchange::TimedOut(bound)) => {
                return Err(anyhow!(
                    "the daemon did not record the limit observations within {}s; not retried \
                     from this process",
                    bound.as_secs()
                ));
            }
            Err(Exchange::Unavailable(_)) => {}
        }
        if !said {
            tracing::warn!(
                component = "ah-cli",
                operation = "limit_write",
                "no daemon records the limit observations, and {why}; retrying for up to \
                 {deadline:?} rather than writing daemon.sqlite"
            );
            said = true;
        }
        let left = deadline.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err(anyhow!(
                "no daemon recorded the limit observations within {deadline:?}, and {why}, so \
                 they are not written to daemon.sqlite"
            ));
        }
        tokio::time::sleep(pause.min(left)).await;
        pause = (pause * 2).min(std::time::Duration::from_secs(30));
    }
}

/// Record the observations in this process (opening, and migrating, the
/// database once), the way the commands did before RA-M1b.
async fn record_directly(
    database: &Path,
    org_id: &str,
    observations: &[WindowObservation],
) -> Result<()> {
    if let Some(parent) = database.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("create the daemon database directory {}", parent.display())
        })?;
    }
    let opened =
        ah_local_db::Database::open_sqlite_path(database, &ah_local_db::PoolConfig::default())
            .await
            .with_context(|| format!("open the daemon database {}", database.display()))?;
    let request = LimitWriteRequest {
        limit_write_version: LIMIT_WRITE_PROTOCOL_VERSION,
        database: database.to_path_buf(),
        org_id: org_id.to_string(),
        observations: observations.to_vec(),
    };
    let reply = perform(&request, &opened).await;
    opened.close().await;
    match reply {
        LimitWriteReply::Done => Ok(()),
        LimitWriteReply::Failed { message } | LimitWriteReply::Unsupported { message } => {
            Err(anyhow!(message))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation() -> WindowObservation {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let windows = ah_account_limits::parse_limit_headers(
            ah_account_limits::LimitProvider::AnthropicApi,
            [
                ("anthropic-ratelimit-requests-limit", "100"),
                ("anthropic-ratelimit-requests-remaining", "42"),
            ],
            now_ms,
        );
        let account = ah_credentials::Account::new(
            "work-s4c".to_string(),
            ah_domain_types::AgentSoftware::Claude,
        );
        ah_credentials::account_limits::probe_observations(&account, &windows, "device-s4c", now_ms)
            .into_iter()
            .next()
            .expect("a probe observation")
    }

    #[test]
    fn a_limit_write_is_recognised_and_round_trips() {
        let bytes = serde_json::to_vec(&LimitWriteRequest {
            limit_write_version: LIMIT_WRITE_PROTOCOL_VERSION,
            database: PathBuf::from("/x/daemon.sqlite"),
            org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
            observations: vec![observation()],
        })
        .expect("encode");
        assert!(is_limit_write_payload(&bytes));
        let decoded: LimitWriteRequest = serde_json::from_slice(&bytes).expect("decode");
        assert_eq!(decoded.observations.len(), 1);
        assert!(!is_limit_write_payload(br#"{"version":1,"run_id":"r"}"#));
        assert!(!is_limit_write_payload(br#"{"ledger_version":1}"#));
    }

    /// FHA-M4: on a hub whose state is in PostgreSQL, with no daemon, the
    /// command retries until its deadline and fails, and never writes the
    /// file (`specs/Auto-Daemonization.md` § "Work that runs once per host").
    #[tokio::test]
    async fn on_a_hub_with_no_daemon_the_command_never_writes_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&path, "hub-test")
            .expect("the hub's marker");
        let route = SessionWriteRoute::new(&path, dir.path().join("server.pid"));
        let deadline = std::time::Duration::from_secs(2);
        let started = std::time::Instant::now();
        let outcome = record_observations_within(
            &route,
            &path,
            ah_local_db::DEFAULT_TENANT_ID,
            &[observation()],
            deadline,
        )
        .await;
        assert!(outcome.is_err(), "no daemon recorded them: {outcome:?}");
        assert!(started.elapsed() >= deadline, "retried until the deadline");
        assert!(!path.exists(), "the command wrote {}", path.display());
    }

    /// With no daemon the command writes the file itself, creating it.
    #[tokio::test]
    async fn with_no_daemon_the_command_records_the_file_itself() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("home").join("daemon.sqlite");
        let route = SessionWriteRoute::new(&path, dir.path().join("server.pid"));
        record_observations_via(
            &route,
            &path,
            ah_local_db::DEFAULT_TENANT_ID,
            &[observation()],
        )
        .await
        .expect("recorded directly");
        assert!(path.is_file(), "the direct write created the file");
        let pool = ah_local_db::connection::open_sqlite_read_only(&path).await.expect("read-only");
        let rows = ah_local_db::AccountLimitStore::new(&pool)
            .latest_windows(ah_local_db::DEFAULT_TENANT_ID, None)
            .await
            .expect("read the windows");
        assert_eq!(rows.len(), 1);
    }
}
