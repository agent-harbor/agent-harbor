// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pacing for background passes over many recordings: the recordings-index
//! backfill and the daemon start's reconciliation of stale recordings.
//!
//! On a hub with tens of thousands of recordings these passes decode one
//! recording after another. Run back to back on an async worker, they held
//! the runtime for whole-recording decodes, and their writes outran the WAL
//! checkpoints, so the hub's requests starved for minutes after a start: a
//! session list took 14-29 s, and once timed out at 60 s (25.2 staging run on a
//! production copy, 2026-11-27). A pass using [`Pace`] decodes on the blocking
//! pool, one recording at a time, and rests after each one: in proportion to
//! the work, so it takes at most about a quarter of the time it runs
//! ([`WORK_SHARE`]), and longer while the database pool has no idle
//! connection, but never longer than [`BUSY_WAIT_CAP`], so the pass still
//! ends under a load that never lets up.

use std::time::Duration;

use sqlx::AnyPool;

/// The share of its running time a paced pass spends working: 1 in
/// `1 + REST_PER_WORK`. A rest of three times the work leaves the pass at
/// about 25 % of one core and of the database, so requests are served beside
/// it at nearly full speed.
pub const REST_PER_WORK: u32 = 3;

/// [`REST_PER_WORK`] as the share it gives the pass, for documentation and
/// tests.
pub const WORK_SHARE: f64 = 1.0 / (1.0 + REST_PER_WORK as f64);

/// The longest rest after one item, however long the item took: a slow
/// item (a very large recording) does not stall the pass for many seconds.
pub const MAX_REST: Duration = Duration::from_secs(1);

/// The longest a pass waits, after one item, for the database pool to show
/// an idle connection. Under a load that never lets up the pool may never
/// show one; the pass then goes on with the next item after this long, so it
/// still ends, at a slow pace.
pub const BUSY_WAIT_CAP: Duration = Duration::from_secs(2);

/// How often a pass waiting for an idle connection looks again.
const BUSY_POLL: Duration = Duration::from_millis(50);

/// The rest a background pass takes between two items (module docs).
#[derive(Clone, Debug, Default)]
pub struct Pace {
    /// The pool whose load the pass yields to; none: rest by the work only.
    pool: Option<AnyPool>,
}

impl Pace {
    /// A pace yielding to `pool`'s load, when given.
    pub fn new(pool: Option<AnyPool>) -> Self {
        Self { pool }
    }

    /// Rest after an item that took `worked`: [`REST_PER_WORK`] times as
    /// long (at most [`MAX_REST`]), then, while the pool is busy (every
    /// connection open and none idle), up to [`BUSY_WAIT_CAP`] more.
    pub async fn rest_after(&self, worked: Duration) {
        let rest = worked.saturating_mul(REST_PER_WORK).min(MAX_REST);
        if rest.is_zero() {
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(rest).await;
        }
        let Some(pool) = self.pool.as_ref() else {
            return;
        };
        let mut waited = Duration::ZERO;
        while pool_is_busy(pool) && waited < BUSY_WAIT_CAP {
            tokio::time::sleep(BUSY_POLL).await;
            waited += BUSY_POLL;
        }
    }
}

/// Whether every connection `pool` may open is open and none is idle: a
/// request needing one now waits. sqlx reports no count of waiters; this is
/// the signal it gives.
fn pool_is_busy(pool: &AnyPool) -> bool {
    pool.num_idle() == 0 && pool.size() >= pool.options().get_max_connections()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rest is three times the work, capped; and a quarter of the time
    /// is the work. Real time, so bounds below are generous for a loaded
    /// host.
    #[tokio::test]
    async fn the_rest_follows_the_work_and_is_capped() {
        let pace = Pace::new(None);
        let started = std::time::Instant::now();
        pace.rest_after(Duration::from_millis(20)).await;
        let rested = started.elapsed();
        assert!(
            rested >= Duration::from_millis(60) && rested < Duration::from_millis(600),
            "rested {rested:?} after 20 ms of work"
        );
        let started = std::time::Instant::now();
        pace.rest_after(Duration::from_secs(30)).await;
        let rested = started.elapsed();
        assert!(
            rested >= MAX_REST && rested < MAX_REST + Duration::from_millis(600),
            "rested {rested:?} after 30 s of work (cap {MAX_REST:?})"
        );
        assert!((WORK_SHARE - 0.25).abs() < f64::EPSILON);
    }
}
