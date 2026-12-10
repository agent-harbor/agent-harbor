// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//! The windows `GET /api/v1/account-limits/sync/windows` serves, from memory
//! (production 0.6.18 fix-forward HF3, 2026-12-01).
//!
//! Every synchronizing device daemon pulls every
//! [`crate::account_limits::sync::ROUND_PERIOD`] (5 s), each asking for the
//! rows written since its cursor less
//! [`crate::account_limits::sync::PULL_OVERLAP_MS`] (60 s). Read from the
//! store, each pull took a pool connection: on production, 1055 pulls in 14
//! minutes spent 99 % of their time waiting for the pool. The latest windows
//! of an organization are a small table (accounts x windows), so they are
//! held here per organization and each pull is filtered in memory:
//!
//! - **Re-read** (one `pulled_windows` read of the whole organization,
//!   single-flight) on the first pull, after a change notice of the
//!   organization (this process's write, at once), after any other notice
//!   (another connection's commit, a lagged channel: every organization),
//!   and at the latest every [`SYNC_WINDOWS_TTL`].
//! - **The answer's `now_ms`** is the clock read before that re-read, not
//!   the time of the pull: a device's next cursor is at most that, so a row
//!   written after the read, even one whose notice raced the read, is newer
//!   than the cursor and served by a later re-read. A row is never skipped;
//!   it is at most [`SYNC_WINDOWS_TTL`] late.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::{AccountLimitStore, PulledWindowRow};
use tokio::sync::broadcast;

use crate::{ServerResult, state::AppState};

/// The longest an organization's windows are served without a re-read when
/// no change notice came.
pub const SYNC_WINDOWS_TTL: Duration = Duration::from_secs(10);

/// The per-database cache of the pulled windows (module docs).
#[derive(Default)]
pub struct SyncWindows {
    inner: Mutex<Inner>,
    /// How many store reads it made (tests, and the revert check).
    reads: AtomicU64,
}

#[derive(Default)]
struct Inner {
    /// The database's change notices, subscribed on first use.
    changes: Option<broadcast::Receiver<ah_local_db::AccountLimitChange>>,
    orgs: HashMap<String, Arc<Held>>,
    /// One re-read at a time per organization.
    gates: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

/// One organization's windows as one read found them.
struct Held {
    rows: Vec<PulledWindowRow>,
    /// The clock read before the read: the answers' `now_ms`.
    read_at_ms: i64,
    fetched: Instant,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl SyncWindows {
    /// The cache of `state`'s database.
    pub fn of(state: &AppState) -> Arc<Self> {
        state.db.extension::<Self>()
    }

    /// How many store reads the cache made.
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    /// `org_id`'s windows written after `changed_since` (all when `None`),
    /// with the `now_ms` to answer with (module docs).
    pub async fn pulled(
        &self,
        state: &AppState,
        org_id: &str,
        changed_since: Option<i64>,
    ) -> ServerResult<(i64, Vec<PulledWindowRow>)> {
        if let Some(held) = self.fresh(state, org_id) {
            return Ok(answer(&held, changed_since));
        }
        let gate = Arc::clone(lock(&self.inner).gates.entry(org_id.to_string()).or_default());
        let _reading = gate.lock().await;
        // Another pull may have re-read it while this one waited.
        if let Some(held) = self.fresh(state, org_id) {
            return Ok(answer(&held, changed_since));
        }
        // The clock first: a row written while the rows are read is newer
        // than `read_at_ms`, so a cursor from this answer serves it again.
        let read_at_ms = chrono::Utc::now().timestamp_millis();
        let rows = AccountLimitStore::new(state.db.pool()).pulled_windows(org_id, None).await?;
        self.reads.fetch_add(1, Ordering::Relaxed);
        let held = Arc::new(Held {
            rows,
            read_at_ms,
            fetched: Instant::now(),
        });
        lock(&self.inner).orgs.insert(org_id.to_string(), Arc::clone(&held));
        Ok(answer(&held, changed_since))
    }

    /// `org_id`'s held windows when no notice and no [`SYNC_WINDOWS_TTL`]
    /// called for a re-read, after applying the notices received since the
    /// last pull.
    fn fresh(&self, state: &AppState, org_id: &str) -> Option<Arc<Held>> {
        let mut inner = lock(&self.inner);
        if inner.changes.is_none() {
            inner.changes = Some(state.db.watch_account_limit_changes());
        }
        let mut forget_all = false;
        let mut forget = Vec::new();
        if let Some(changes) = inner.changes.as_mut() {
            loop {
                match changes.try_recv() {
                    Ok(change) => match (change.origin, change.org_id) {
                        (ah_local_db::ChangeOrigin::InProcess, Some(org)) => forget.push(org),
                        // Another connection's commit, or a notice naming no
                        // organization.
                        _ => forget_all = true,
                    },
                    Err(broadcast::error::TryRecvError::Lagged(_)) => forget_all = true,
                    Err(_) => break,
                }
            }
        }
        if forget_all {
            inner.orgs.clear();
        } else {
            for org in forget {
                inner.orgs.remove(&org);
            }
        }
        inner
            .orgs
            .get(org_id)
            .filter(|held| held.fetched.elapsed() < SYNC_WINDOWS_TTL)
            .cloned()
    }
}

/// The held rows written after `changed_since`, with the held read's clock.
fn answer(held: &Held, changed_since: Option<i64>) -> (i64, Vec<PulledWindowRow>) {
    let rows = held
        .rows
        .iter()
        .filter(|pulled| changed_since.is_none_or(|since| pulled.row.updated_at_ms > since))
        .cloned()
        .collect();
    (held.read_at_ms, rows)
}

#[cfg(test)]
mod tests {
    use ah_account_limits::{
        LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
        WindowStatus, WindowValues,
    };
    use ah_local_db::{DEFAULT_TENANT_ID, Database, PoolConfig};

    use super::*;

    /// A five-hour reading of `used_percent` for `claude:work-a`, written
    /// through `store`.
    async fn record(store: &AccountLimitStore<'_>, used_percent: f64) {
        let at = chrono::Utc::now().timestamp_millis();
        let observation = WindowObservation {
            values: WindowValues {
                account_id: "claude:work-a".to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(at + 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms: at,
                source: LimitSource::ProxyHeader,
                source_detail: None,
                device_id: "dev-hf3".to_string(),
                observation_id: ObservationId::generate(at),
            },
            observed_at_raw_ms: at,
            reset_basis: ResetBasis::Absolute,
        };
        store
            .record_observation(DEFAULT_TENANT_ID, &observation, None, at)
            .await
            .expect("record a reading");
    }

    fn used(rows: &[PulledWindowRow]) -> Vec<Option<f64>> {
        rows.iter().map(|pulled| pulled.row.values.used_percent).collect()
    }

    /// Production 0.6.18 HF3: device pulls answer from the held windows. After
    /// the first pull, 50 pulls (each asking for the last minute, as a device's
    /// cursor does) make no store read and answer with the first read's
    /// clock. A write this process announces is seen by the next pull, and a
    /// write through another connection within [`SYNC_WINDOWS_TTL`].
    ///
    /// Revert check: read the store on every pull (`fresh` answering `None`),
    /// and the 50 pulls make 50 reads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn pulls_answer_from_memory_and_see_writes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("daemon.sqlite");
        let config = crate::ServerConfig {
            database_path: path.to_string_lossy().to_string(),
            ..crate::ServerConfig::default()
        };
        let deps = Box::pin(crate::dependencies::DefaultServerDependencies::new_read_only(config))
            .await
            .expect("dependencies");
        let (state, _aborts) = deps.into_state_with_abort_handles();
        record(&AccountLimitStore::for_database(&state.db), 20.0).await;
        let cache = SyncWindows::of(&state);

        let (first_now, rows) =
            cache.pulled(&state, DEFAULT_TENANT_ID, None).await.expect("first pull");
        assert_eq!(used(&rows), vec![Some(20.0)]);
        assert_eq!(cache.reads(), 1, "the first pull reads the store");
        let cursor = first_now - 60_000;
        for _ in 0..50 {
            let (now, rows) =
                cache.pulled(&state, DEFAULT_TENANT_ID, Some(cursor)).await.expect("a pull");
            assert_eq!((now, used(&rows)), (first_now, vec![Some(20.0)]));
        }
        assert_eq!(
            cache.reads(),
            1,
            "50 pulls within the TTL make no store read"
        );
        let (_, rows) =
            cache.pulled(&state, DEFAULT_TENANT_ID, Some(first_now)).await.expect("a pull");
        assert!(
            rows.is_empty(),
            "nothing written after the held read: {rows:?}"
        );

        // This process's write: seen by the next pull.
        record(&AccountLimitStore::for_database(&state.db), 55.0).await;
        let (_, rows) =
            cache.pulled(&state, DEFAULT_TENANT_ID, Some(cursor)).await.expect("a pull");
        assert_eq!(used(&rows), vec![Some(55.0)], "an announced write, at once");
        assert_eq!(cache.reads(), 2);

        // Another connection's write: seen within the TTL.
        let other = Database::open_sqlite_path(&path, &PoolConfig::default())
            .await
            .expect("another connection");
        record(&AccountLimitStore::new(other.pool()), 77.0).await;
        let deadline = Instant::now() + SYNC_WINDOWS_TTL + Duration::from_secs(3);
        loop {
            let (_, rows) =
                cache.pulled(&state, DEFAULT_TENANT_ID, Some(cursor)).await.expect("a pull");
            if used(&rows) == vec![Some(77.0)] {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "another connection's write within the TTL"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
