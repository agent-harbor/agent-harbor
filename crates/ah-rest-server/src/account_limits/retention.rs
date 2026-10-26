// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! History retention of the account limits store
//! (`specs/Account-Limits-Dashboard.md` § `account_limit_observations`,
//! "Retention"; milestone AL18).
//!
//! Every open server that serves the store (a device daemon, and
//! `ah server start`, which stores the observations its devices push) prunes
//! `account_limit_observations` to the retention tiers on a timer of its own:
//! once [`FIRST_PRUNE_DELAY`] after start, then every [`PRUNE_PERIOD`]. It is
//! not the refresh scheduler's tick, although the milestone allowed that: the
//! scheduler runs in device daemons only and its tick returns early while
//! refresh is off, yet a server is where history from many devices
//! accumulates, so one timer serves both (recorded in the milestone's AL18
//! deviations).
//!
//! The store keeps whatever synchronization still needs
//! ([`ah_local_db::AccountLimitStore::prune_history`]); this module tells it
//! which rows are this device's own and whether a configured `sync-server`
//! has not acknowledged anything yet ([`hold_for`]).

use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{AccountLimitStore, Database, PruneReport, UnsyncedHold};

use crate::account_limits::sync::SyncStatusHandle;

/// How often the history is pruned. The tiers are hours and days wide, so an
/// hour's delay keeps at most one hour's extra rows.
pub const PRUNE_PERIOD: Duration = Duration::from_secs(60 * 60);

/// The wait before the first pass after start: long enough for the sync
/// worker to publish whether a `sync-server` is configured (it does so at
/// its first round), which [`hold_for`] reads.
pub const FIRST_PRUNE_DELAY: Duration = Duration::from_secs(5 * 60);

/// What this server must hold back from pruning: with its own device id, its
/// own observations no server has acknowledged. A device whose sync worker
/// reports `connecting` or `unreachable` synchronizes but may have no cursor
/// yet; with a cursor, the store holds the rows after its acknowledgement
/// whatever the state. `None` (no device id: nothing is pushed from here).
pub fn hold_for<'a>(
    own_device_id: Option<&'a str>,
    sync_state: Option<&str>,
) -> Option<UnsyncedHold<'a>> {
    own_device_id.map(|own_device_id| UnsyncedHold {
        own_device_id,
        sync_without_cursor: matches!(sync_state, Some("connecting" | "unreachable")),
    })
}

/// One pruning pass over every organization of `database` at `now_ms`.
pub async fn prune_once(
    database: &Database,
    own_device_id: Option<&str>,
    sync: &SyncStatusHandle,
    now_ms: i64,
) -> ah_local_db::Result<PruneReport> {
    let state = sync.status().map(|status| status.state);
    AccountLimitStore::new(database.pool())
        .prune_history(now_ms, hold_for(own_device_id, state.as_deref()))
        .await
}

/// Prune `database`'s history on [`PRUNE_PERIOD`] until the task is aborted.
/// A failed pass is logged and retried at the next period.
pub fn spawn_history_retention(
    database: Arc<Database>,
    own_device_id: Option<String>,
    sync: SyncStatusHandle,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_PRUNE_DELAY).await;
        let mut interval = tokio::time::interval(PRUNE_PERIOD);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let now = chrono::Utc::now().timestamp_millis();
            match prune_once(&database, own_device_id.as_deref(), &sync, now).await {
                Ok(report) if report.deleted > 0 => tracing::debug!(
                    deleted = report.deleted,
                    "account limits: history pruned to the retention tiers"
                ),
                Ok(_) => {}
                // A database error names no credential.
                Err(error) => tracing::warn!(
                    %error,
                    "account limits: the history could not be pruned"
                ),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a device id holds anything back, and only a sync worker that
    /// synchronizes without an acknowledgement yet holds every own row.
    #[test]
    fn the_hold_follows_the_device_id_and_the_sync_state() {
        assert_eq!(hold_for(None, Some("connecting")), None);
        for (state, without_cursor) in [
            (None, false),
            (Some("local"), false),
            (Some("connected"), false),
            (Some("connecting"), true),
            (Some("unreachable"), true),
        ] {
            assert_eq!(
                hold_for(Some("dev-a"), state),
                Some(UnsyncedHold {
                    own_device_id: "dev-a",
                    sync_without_cursor: without_cursor,
                }),
                "{state:?}"
            );
        }
    }
}
