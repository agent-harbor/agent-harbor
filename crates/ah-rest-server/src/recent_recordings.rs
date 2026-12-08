// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//! The newest listable recordings and their parsed summaries, held in memory
//! per database (production 0.6.18 fix-forward HF7, 2026-12-01).
//!
//! A session list on a single-user server with recordings (every WebUI list:
//! the dashboard's `perPage=50`, the sidebar's `perPage=200`, none filtered by
//! status) reads, besides its store prefix, the newest listable recordings
//! (`legacy_recording_scan_limit`, up to `LEGACY_RECORDING_SCAN_MAX`) and their
//! summaries, and the recording-only count reads the newest
//! `LEGACY_RECORDING_SCAN_MAX` again: about 15
//! pool acquisitions per list on production, with every fold state parsed.
//! Those come from here instead:
//!
//! - **Loaded** on the first use, and again at the latest every
//!   [`RECENT_RECORDINGS_TTL`]: one read of the newest
//!   [`RECENT_RECORDINGS_HELD`] listable ids and one of their rows, parsed on
//!   the blocking pool.
//! - **Kept current per row** by the summary maintainer's commit hook
//!   ([`crate::roster::recording_folded`], called after every row it writes
//!   or removes): a written row replaces its entry (or leaves when it is not
//!   listable), a removed one leaves at once. A live recording's every fold
//!   is one entry updated, not a reload.
//! - A writer that is not the maintainer is seen at the next load, within
//!   [`RECENT_RECORDINGS_TTL`].
//!
//! It answers a list's candidates (any limit up to [`RECENT_RECORDINGS_HELD`])
//! in the store's own order (newest `recording_modified_ms` first, then
//! `session_id`), and the summaries it holds; a summary it does not hold is
//! read from the store as before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::{RecordingSummaries, RecordingSummaryRecord};

use crate::handlers::sessions::LegacySessionEventSummary;
use crate::state::AppState;

/// How many of the newest listable recordings are held: the deepest a list
/// reads them (`LEGACY_RECORDING_SCAN_MAX`).
pub const RECENT_RECORDINGS_HELD: usize = 1_000;

/// The longest the held recordings go without a reload.
pub const RECENT_RECORDINGS_TTL: Duration = Duration::from_secs(30);

/// One held recording.
#[derive(Clone)]
struct Held {
    modified_ms: i64,
    summary: Arc<LegacySessionEventSummary>,
}

#[derive(Default)]
struct Inner {
    /// When the entries were loaded; `None` before the first load.
    loaded: Option<Instant>,
    entries: HashMap<String, Held>,
    /// While a load reads the store: the rows written meanwhile, applied on
    /// top of what it read (it may have read before their commit).
    since_load: Option<Vec<(String, Option<Held>)>>,
}

/// The newest listable recordings of one database (module docs).
#[derive(Default)]
pub struct RecentRecordings {
    inner: Mutex<Inner>,
    /// One load at a time.
    loading: tokio::sync::Mutex<()>,
    /// How many loads read the store (tests, and the revert check).
    loads: AtomicU64,
}

impl std::fmt::Debug for RecentRecordings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecentRecordings")
            .field("held", &lock(&self.inner).entries.len())
            .field("loads", &self.loads())
            .finish_non_exhaustive()
    }
}

fn lock(inner: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl RecentRecordings {
    /// How many loads read the store.
    pub fn loads(&self) -> u64 {
        self.loads.load(Ordering::Relaxed)
    }

    /// The maintainer committed `row` for `session_id`, or removed its row
    /// (`None`): update its entry. Nothing is held before the first load.
    pub fn written(&self, session_id: &str, row: Option<&RecordingSummaryRecord>) {
        let held = row.filter(|row| row.is_listable()).and_then(|row| {
            crate::recording_summaries::listed_summary_of(row).map(|summary| Held {
                modified_ms: row.recording_modified_ms,
                summary: Arc::new(summary),
            })
        });
        let mut inner = lock(&self.inner);
        if let Some(since_load) = inner.since_load.as_mut() {
            since_load.push((session_id.to_string(), held.clone()));
        }
        if inner.loaded.is_none() {
            return;
        }
        match held {
            Some(held) => {
                inner.entries.insert(session_id.to_string(), held);
            }
            None => {
                inner.entries.remove(session_id);
            }
        }
    }

    /// Load the entries when none are held or [`RECENT_RECORDINGS_TTL`]
    /// passed; `false` when the store could not be read (the caller reads it
    /// itself).
    async fn ensure_loaded(&self, state: &AppState) -> bool {
        let fresh = |inner: &Inner| {
            inner.loaded.is_some_and(|loaded| loaded.elapsed() < RECENT_RECORDINGS_TTL)
        };
        if fresh(&lock(&self.inner)) {
            return true;
        }
        let _loading = self.loading.lock().await;
        if fresh(&lock(&self.inner)) {
            return true;
        }
        lock(&self.inner).since_load = Some(Vec::new());
        // The list's newest recordings, read on the read pool (HPA-AREQ5).
        let pool = state.db.read_pool();
        let ids = match RecordingSummaries::listable_ids(pool, None, Some(RECENT_RECORDINGS_HELD))
            .await
        {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!("loading the newest recordings failed: {error:#}");
                lock(&self.inner).since_load = None;
                return false;
            }
        };
        let rows = match RecordingSummaries::listed(pool, &ids).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!("loading the newest recordings' summaries failed: {error:#}");
                lock(&self.inner).since_load = None;
                return false;
            }
        };
        let parsed = crate::handlers::sessions::off_worker(move || {
            rows.iter()
                .filter_map(|row| {
                    let summary = crate::recording_summaries::listed_summary_of(row)?;
                    Some((
                        row.session_id.clone(),
                        Held {
                            modified_ms: row.recording_modified_ms,
                            summary: Arc::new(summary),
                        },
                    ))
                })
                .collect::<HashMap<_, _>>()
        })
        .await;
        // The runtime is shutting down: the caller reads the store.
        let Ok(entries) = parsed else {
            lock(&self.inner).since_load = None;
            return false;
        };
        self.loads.fetch_add(1, Ordering::Relaxed);
        let mut inner = lock(&self.inner);
        inner.entries = entries;
        for (session_id, held) in inner.since_load.take().unwrap_or_default() {
            match held {
                Some(held) => {
                    inner.entries.insert(session_id, held);
                }
                None => {
                    inner.entries.remove(&session_id);
                }
            }
        }
        inner.loaded = Some(Instant::now());
        true
    }

    /// The newest listable recordings' ids modified at or after `since_ms`,
    /// at most `limit`, in the store's order; `None` when this cannot answer
    /// (no limit, a limit past [`RECENT_RECORDINGS_HELD`], or the store failed).
    pub(crate) async fn listable_ids(
        &self,
        state: &AppState,
        since_ms: Option<i64>,
        limit: Option<usize>,
    ) -> Option<Vec<String>> {
        let limit = limit.filter(|limit| *limit <= RECENT_RECORDINGS_HELD)?;
        if !self.ensure_loaded(state).await {
            return None;
        }
        let inner = lock(&self.inner);
        let mut newest = inner
            .entries
            .iter()
            .filter(|(_, held)| since_ms.is_none_or(|since| held.modified_ms >= since))
            .map(|(id, held)| (held.modified_ms, id.as_str()))
            .collect::<Vec<_>>();
        // The store's order: `recording_modified_ms DESC, session_id`.
        newest.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        Some(newest.into_iter().take(limit).map(|(_, id)| id.to_string()).collect())
    }

    /// The summaries held for `session_ids`, and the ids not held (to be read
    /// from the store); `None` when the store could not be read.
    pub(crate) async fn summaries(
        &self,
        state: &AppState,
        session_ids: &[String],
    ) -> Option<(HashMap<String, LegacySessionEventSummary>, Vec<String>)> {
        if !self.ensure_loaded(state).await {
            return None;
        }
        let inner = lock(&self.inner);
        let mut held = HashMap::new();
        let mut missing = Vec::new();
        for id in session_ids {
            match inner.entries.get(id) {
                Some(entry) => {
                    held.insert(id.clone(), LegacySessionEventSummary::clone(&entry.summary));
                }
                None => missing.push(id.clone()),
            }
        }
        Some((held, missing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HPA-AREQ5 (production 0.6.18 hff15): the newest recordings load on
    /// the read pool, so a session list's candidates come while every
    /// connection of the main pool is held (as production's saturated pool,
    /// 10 of 10 in use with about 25 waiting, held them).
    ///
    /// Revert check: the load on the main pool again (`state.db.pool()`): it
    /// waits for a connection past the bound ("the newest recordings waited
    /// for a main-pool connection").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_newest_recordings_load_while_the_main_pool_is_held() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = crate::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind address"),
            database_path: dir.path().join("rest.sqlite").to_string_lossy().to_string(),
            ..crate::ServerConfig::default()
        };
        let (state, aborts) = crate::dependencies::DefaultServerDependencies::new_read_only(config)
            .await
            .expect("server state")
            .into_state_with_abort_handles();
        // Vacuity guard: a file database has a read pool of its own (on an
        // in-memory one it is the main pool and this would prove nothing).
        assert!(
            !std::ptr::eq(state.db.pool(), state.db.read_pool()),
            "the file database has its own read pool"
        );

        let pool = state.db.pool();
        let size = pool.options().get_max_connections();
        let mut held = Vec::new();
        for _ in 0..size {
            held.push(
                tokio::time::timeout(Duration::from_secs(10), pool.acquire())
                    .await
                    .expect("a main-pool connection within 10 s")
                    .expect("a main-pool connection"),
            );
        }

        let recent = RecentRecordings::default();
        let loaded = tokio::time::timeout(
            Duration::from_secs(5),
            recent.listable_ids(&state, None, Some(50)),
        )
        .await;
        assert!(
            matches!(loaded, Ok(Some(_))) && recent.loads() == 1,
            "the newest recordings waited for a main-pool connection (all {size} held): {:?}, \
             {} loads",
            loaded.map(|ids| ids.map(|ids| ids.len())),
            recent.loads()
        );
        drop(held);
        for abort in aborts {
            abort.abort();
        }
    }
}
