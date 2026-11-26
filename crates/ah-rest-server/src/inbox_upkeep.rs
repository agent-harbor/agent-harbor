// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox's upkeep off the request path (Hub Hot-Path Performance HHP-M3,
//! audit row L6; `specs/REST-Service/API.md` § Hot-path performance
//! architecture).
//!
//! Two reads of `GET /api/v1/inbox` cost the whole history, every poll:
//!
//! - the **drift repair** ([`crate::wait_state::catch_up_statuses`] over every
//!   row): a join of every wait-state row with its session, and a write per
//!   row whose session's status changed without it;
//! - the **completeness count** ([`ah_local_db::SessionWaitStateStore::progress`]):
//!   a count over the union of every session and every recording.
//!
//! Both answer questions whose answers move slowly, so they are refreshed
//! here in the background, at most every [`REFRESH_INTERVAL`], and only
//! while the inbox is read: a refresh starts when a read finds the last one
//! older than that, and the read does not wait for it. The read uses the
//! count of the last refresh once that count is complete (every session has
//! a complete row). While it is not (after a start, during the backfill,
//! which is when an operator watches it), the read counts as it did before,
//! so the `backfill` progress it shows is exact. The status a request needs now, it takes from
//! the roster of active sessions instead ([`crate::wait_state::waiting_at_status`]),
//! so a session whose status ended its wait leaves the inbox at once; only a
//! row that a status changed outside this process would turn waiting waits
//! for the next refresh to be written.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::WaitStateProgress;

/// The most often the upkeep runs, while the inbox is read.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// The inbox's background upkeep (module docs). Cheap to share.
#[derive(Debug, Default)]
pub struct InboxUpkeep {
    /// The completeness count of the last refresh.
    progress: Mutex<Option<WaitStateProgress>>,
    /// When the last refresh started.
    started: Mutex<Option<Instant>>,
    /// Whether a refresh runs now: at most one at a time.
    running: AtomicBool,
}

impl InboxUpkeep {
    /// The completeness count for a read of the inbox (module docs): the
    /// last one, when it was complete, with a refresh started in the
    /// background when the last started more than [`REFRESH_INTERVAL`] ago;
    /// otherwise counted now. `None` when no count could be made.
    pub async fn progress(self: &Arc<Self>, pool: &sqlx::AnyPool) -> Option<WaitStateProgress> {
        let last = *lock(&self.progress);
        if let Some(last) = last.filter(is_complete) {
            self.refresh_if_due(pool);
            return Some(last);
        }
        // The drift repair is due all the same: the first read after a start
        // (when an operator's restart may have drifted many rows) starts it.
        self.refresh_if_due(pool);
        match ah_local_db::SessionWaitStateStore::progress(
            pool,
            crate::wait_state::WAIT_FOLD_VERSION,
        )
        .await
        {
            Ok(progress) => {
                *lock(&self.progress) = Some(progress);
                Some(progress)
            }
            Err(error) => {
                // The items stand without it: they are what the rows say.
                tracing::warn!("inbox: could not count the sessions' wait states: {error:#}");
                last
            }
        }
    }

    fn refresh_if_due(self: &Arc<Self>, pool: &sqlx::AnyPool) {
        let due = lock(&self.started).is_none_or(|started| started.elapsed() >= REFRESH_INTERVAL);
        if !due || self.running.swap(true, Ordering::AcqRel) {
            return;
        }
        *lock(&self.started) = Some(Instant::now());
        let upkeep = Arc::clone(self);
        let pool = pool.clone();
        tokio::spawn(async move {
            upkeep.refresh(&pool).await;
            upkeep.running.store(false, Ordering::Release);
        });
    }

    /// Repair the rows whose status drifted, then count the rows.
    async fn refresh(&self, pool: &sqlx::AnyPool) {
        let started = Instant::now();
        match crate::wait_state::catch_up_statuses(pool, None).await {
            Ok(changed) if changed > 0 => {
                tracing::debug!(
                    changed,
                    "inbox upkeep: caught up wait-state rows with their sessions"
                );
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!("inbox upkeep: catching up the wait-state rows failed: {error:#}")
            }
        }
        match ah_local_db::SessionWaitStateStore::progress(
            pool,
            crate::wait_state::WAIT_FOLD_VERSION,
        )
        .await
        {
            Ok(progress) => *lock(&self.progress) = Some(progress),
            Err(error) => {
                tracing::warn!("inbox upkeep: could not count the sessions' wait states: {error:#}")
            }
        }
        let elapsed = started.elapsed();
        if elapsed >= Duration::from_secs(1) {
            tracing::info!(
                elapsed_ms = elapsed.as_millis() as u64,
                "inbox upkeep: refresh was slow"
            );
        }
    }
}

/// Whether every session has a complete row: nothing for a reader to wait
/// for, so the count can be refreshed off the request path.
fn is_complete(progress: &WaitStateProgress) -> bool {
    progress.done >= progress.total && progress.unknown == 0
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
