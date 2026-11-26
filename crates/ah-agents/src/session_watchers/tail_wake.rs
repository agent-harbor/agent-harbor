// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a tail watcher waits, at the end of its source, for more to be
//! written (`specs/AHR-Event-Fusion.md` § "Tail wakeups").
//!
//! A watcher on its own polls: it looks at its file again every
//! [`DEFAULT_POLL_INTERVAL`], 20 times a second whether anything was written
//! or not. A recording already watches its native session's files for
//! discovery (its own watch or the daemon's, `discovery_wake`), and that
//! watch reports each change by path. The recording hands each watcher it
//! starts a [`TailWake::nudged`] wake and passes on every change to the
//! watcher's file ([`TailNudger::nudge`]). The watcher then looks again when
//! its file changed, and otherwise only every `fallback`, the bound on a
//! nudge that never came.
//!
//! A nudge is never lost: one given while the watcher is reading is kept
//! (a [`Notify`] permit) and ends its next wait at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;

use super::DEFAULT_POLL_INTERVAL;

/// How a tail watcher waits at the end of its source. The default polls
/// every [`DEFAULT_POLL_INTERVAL`].
#[derive(Debug, Clone, Default)]
pub struct TailWake {
    nudged: Option<Arc<Nudges>>,
}

#[derive(Debug)]
struct Nudges {
    notify: Notify,
    /// The longest wait without a nudge.
    fallback: Duration,
    /// Every wait that ended, nudged or not: what an idle source costs.
    wakeups: Arc<AtomicU64>,
}

/// Tells the watcher holding the matching [`TailWake`] that its source
/// changed.
#[derive(Debug, Clone)]
pub struct TailNudger(Arc<Nudges>);

impl TailNudger {
    /// The source changed: end the watcher's current wait, or its next one
    /// at once.
    pub fn nudge(&self) {
        self.0.notify.notify_one();
    }
}

impl TailWake {
    /// A wake that polls every [`DEFAULT_POLL_INTERVAL`], as a watcher
    /// nothing nudges must.
    pub fn polling() -> Self {
        Self::default()
    }

    /// A wake that ends on a nudge from the returned [`TailNudger`], and
    /// otherwise after `fallback`. Each ended wait is counted in `wakeups`.
    pub fn nudged(fallback: Duration, wakeups: Arc<AtomicU64>) -> (Self, TailNudger) {
        let nudges = Arc::new(Nudges {
            notify: Notify::new(),
            fallback,
            wakeups,
        });
        (
            Self {
                nudged: Some(Arc::clone(&nudges)),
            },
            TailNudger(nudges),
        )
    }

    /// Wait until the source may hold more: a nudge, or the poll interval or
    /// the fallback.
    pub async fn wait(&self) {
        self.wait_at_most(Duration::MAX).await;
    }

    /// [`Self::wait`], for at most `bound`: a watcher that holds records for
    /// a time (Claude Code's causal gate) wakes when the hold ends.
    pub async fn wait_at_most(&self, bound: Duration) {
        match &self.nudged {
            None => tokio::time::sleep(DEFAULT_POLL_INTERVAL.min(bound)).await,
            Some(nudges) => {
                let _ = tokio::time::timeout(nudges.fallback.min(bound), nudges.notify.notified())
                    .await;
                nudges.wakeups.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// End the watcher's current wait (or its next one) at once: it is
    /// being stopped, and must see that now rather than after the fallback.
    pub fn interrupt(&self) {
        if let Some(nudges) = &self.nudged {
            nudges.notify.notify_one();
        }
    }

    /// Whether this wake is nudged (rather than polling).
    pub fn is_nudged(&self) -> bool {
        self.nudged.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_polling_wake_waits_the_poll_interval() {
        let started = tokio::time::Instant::now();
        TailWake::polling().wait().await;
        assert_eq!(started.elapsed(), DEFAULT_POLL_INTERVAL);
    }

    #[tokio::test(start_paused = true)]
    async fn a_nudged_wake_waits_for_its_nudge_or_its_fallback() {
        let wakeups = Arc::new(AtomicU64::new(0));
        let (wake, nudger) = TailWake::nudged(Duration::from_secs(30), Arc::clone(&wakeups));
        let started = tokio::time::Instant::now();
        wake.wait().await;
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(30),
            "no nudge: the fallback"
        );

        let waiting = tokio::spawn({
            let wake = wake.clone();
            async move {
                let started = tokio::time::Instant::now();
                wake.wait().await;
                started.elapsed()
            }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        nudger.nudge();
        let waited = waiting.await.unwrap();
        assert!(
            waited < Duration::from_secs(2),
            "nudged after 1 s, woke after {waited:?}"
        );
        assert_eq!(wakeups.load(Ordering::Relaxed), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_nudge_given_while_reading_ends_the_next_wait_at_once() {
        let (wake, nudger) = TailWake::nudged(Duration::from_secs(30), Arc::default());
        nudger.nudge();
        let started = tokio::time::Instant::now();
        wake.wait().await;
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_bounded_wait_ends_at_its_bound() {
        let (wake, _nudger) = TailWake::nudged(Duration::from_secs(30), Arc::default());
        let started = tokio::time::Instant::now();
        wake.wait_at_most(Duration::from_millis(50)).await;
        assert_eq!(started.elapsed(), Duration::from_millis(50));
    }
}
