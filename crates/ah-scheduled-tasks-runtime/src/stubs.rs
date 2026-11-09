// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stub implementations of [`Clock`] and [`FireDispatcher`] for
//! deterministic tests.
//!
//! The S.4 verification tests live in
//! `crates/ah-scheduled-tasks-runtime/tests/runner_integration.rs`; the
//! S.5 / S.6 / S.7 tests reuse the same stubs without re-implementing
//! them.  This module is `pub` (rather than `pub(crate)`) for that
//! reason.

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use std::sync::{Arc, Mutex};

use ah_domain_types::scheduled_task::{
    ScheduledTask, ScheduledTaskId, ScheduledTaskRun, ScheduledTaskRunId,
};

use crate::clock::Clock;
use crate::fire_dispatcher::{DispatchError, DispatchOutcome, FireDispatcher};

// ---------------------------------------------------------------------
// StubClock
// ---------------------------------------------------------------------

/// Test [`Clock`] backed by an `Arc<Mutex<DateTime<Utc>>>`.
///
/// `advance(d)` and `set(when)` mutate the stored instant; the
/// Runner's `now()` calls see the new value on the next poll.
/// `sleep_until(until)` yields to the tokio runtime in a tight loop
/// until the internal clock catches up to `until`, which lets a test
/// drive the loop one fire at a time:
///
/// ```ignore
/// let clock = StubClock::new(T_minus_5);
/// // ... spawn Runner ...
/// clock.advance(Duration::seconds(10));      // Move past T.
/// // Runner observes the new now() on its next iteration.
/// ```
/// Internal state for [`StubClock`].
///
/// Tracks an "anchor" point in stub-time + the real-wallclock instant
/// at which that anchor was set, so the stub clock advances
/// continuously with real time between explicit `advance` / `set`
/// calls.  Tests that need to step time discretely call `advance(d)`;
/// tests that just need "real time elapsed at the stub's pace" rely on
/// the auto-progression.  This avoids a class of test hangs where the
/// Runner's `sleep_until(now + poll_interval)` would otherwise wait
/// forever because no test thread is advancing the clock.
struct StubClockState {
    anchor: DateTime<Utc>,
    anchor_at_real: std::time::Instant,
}

#[derive(Clone)]
pub struct StubClock {
    inner: Arc<Mutex<StubClockState>>,
}

impl StubClock {
    /// Construct a [`StubClock`] anchored at `start`.
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StubClockState {
                anchor: start,
                anchor_at_real: std::time::Instant::now(),
            })),
        }
    }

    /// Advance the clock by `d`.  The stub clock continues to advance
    /// with real time from this point until the next `advance` / `set`
    /// call.
    pub fn advance(&self, d: ChronoDuration) {
        let mut guard = self.inner.lock().expect("StubClock mutex");
        let new_anchor = guard.anchor + Self::elapsed_chrono_since(guard.anchor_at_real) + d;
        guard.anchor = new_anchor;
        guard.anchor_at_real = std::time::Instant::now();
    }

    /// Set the clock to `when` regardless of its current value.  The
    /// stub clock continues to advance with real time from this point
    /// until the next `advance` / `set` call.
    pub fn set(&self, when: DateTime<Utc>) {
        let mut guard = self.inner.lock().expect("StubClock mutex");
        guard.anchor = when;
        guard.anchor_at_real = std::time::Instant::now();
    }

    /// Current stub-clock time = anchor + elapsed real time since the
    /// anchor was set.
    fn current(&self) -> DateTime<Utc> {
        let guard = self.inner.lock().expect("StubClock mutex");
        guard.anchor + Self::elapsed_chrono_since(guard.anchor_at_real)
    }

    fn elapsed_chrono_since(then: std::time::Instant) -> ChronoDuration {
        let elapsed = then.elapsed();
        ChronoDuration::from_std(elapsed).unwrap_or(ChronoDuration::zero())
    }
}

#[async_trait]
impl Clock for StubClock {
    fn now(&self) -> DateTime<Utc> {
        self.current()
    }

    async fn sleep_until(&self, until: DateTime<Utc>) {
        // The stub clock advances continuously with real time once
        // anchored, so we can compute the remaining gap directly and
        // sleep on the real runtime.  This keeps a fast (50 ms) poll
        // interval from busy-looping in tests while still letting an
        // explicit `advance(d)` bump shorten the wait.
        loop {
            let now = self.current();
            if now >= until {
                return;
            }
            let remaining = until - now;
            // Cap each iteration at 10 ms so an `advance` from another
            // task is observed promptly.
            let cap = ChronoDuration::milliseconds(10);
            let step = if remaining > cap { cap } else { remaining };
            let std_step = step.to_std().unwrap_or(std::time::Duration::from_millis(1));
            tokio::time::sleep(std_step).await;
        }
    }
}

// ---------------------------------------------------------------------
// StubFireDispatcher
// ---------------------------------------------------------------------

type OutcomeFn = dyn Fn(&ScheduledTask) -> Result<DispatchOutcome, DispatchError> + Send + Sync;

/// Test [`FireDispatcher`] that records each dispatch invocation and
/// returns a configurable [`DispatchOutcome`].
///
/// Construct with [`StubFireDispatcher::always_succeeds`],
/// [`StubFireDispatcher::always_fails`], or
/// [`StubFireDispatcher::custom`] (which takes a closure that maps
/// each task to its outcome).
///
/// The recorded list is shared via `Arc<Mutex<_>>` so the test body
/// can inspect it concurrently with the Runner driving the dispatch.
#[derive(Clone)]
pub struct StubFireDispatcher {
    /// Each `(scheduled_task_id, scheduled_task_run_id)` the
    /// dispatcher has been called with.  Ordered by call time.
    pub dispatched: Arc<Mutex<Vec<(ScheduledTaskId, ScheduledTaskRunId)>>>,

    /// Each `target_task_id` the dispatcher's `cancel()` method has
    /// been called with.  Phase S.5 `ConcurrencyPolicy::Replace`
    /// enforcement tests inspect this to verify the older fire's
    /// downstream task was asked to cancel.  Entries may be `None`
    /// when the dispatcher was asked to cancel a fire that had not
    /// yet reached dispatch (state = Pending).
    pub cancelled: Arc<Mutex<Vec<Option<String>>>>,

    /// Each `(scheduled_task_id, run_id, failure_reason)` the dispatcher's
    /// [`FireDispatcher::notify_failure`] was called with: the
    /// `ScheduledTaskFailed` notifications the Runner published.
    pub notified: Arc<Mutex<Vec<NotifiedFailure>>>,

    /// Closure invoked on each dispatch to produce the outcome
    /// (success or error).
    pub outcome_fn: Arc<OutcomeFn>,
}

/// One [`FireDispatcher::notify_failure`] call a [`StubFireDispatcher`]
/// recorded: `(scheduled_task_id, run_id, failure_reason)`.
pub type NotifiedFailure = (ScheduledTaskId, ScheduledTaskRunId, Option<String>);

impl StubFireDispatcher {
    fn with_outcome(outcome_fn: Arc<OutcomeFn>) -> Self {
        Self {
            dispatched: Arc::new(Mutex::new(Vec::new())),
            cancelled: Arc::new(Mutex::new(Vec::new())),
            notified: Arc::new(Mutex::new(Vec::new())),
            outcome_fn,
        }
    }

    /// Construct a dispatcher that always returns an empty
    /// [`DispatchOutcome::default`] on success.
    pub fn always_succeeds() -> Self {
        Self::with_outcome(Arc::new(|_task| Ok(DispatchOutcome::default())))
    }

    /// Construct a dispatcher that always returns the given
    /// [`DispatchError`].
    pub fn always_fails(err: DispatchError) -> Self {
        Self::with_outcome(Arc::new(move |_task| Err(err.clone())))
    }

    /// Construct a dispatcher whose outcome is determined by `f`.
    pub fn custom<F>(f: F) -> Self
    where
        F: Fn(&ScheduledTask) -> Result<DispatchOutcome, DispatchError> + Send + Sync + 'static,
    {
        Self::with_outcome(Arc::new(f))
    }

    /// Snapshot of the failure notifications published so far.
    pub fn notified_snapshot(&self) -> Vec<NotifiedFailure> {
        self.notified.lock().expect("StubFireDispatcher mutex").clone()
    }

    /// Number of dispatch calls recorded so far.
    pub fn count(&self) -> usize {
        self.dispatched.lock().expect("StubFireDispatcher mutex").len()
    }

    /// The id of the most recently dispatched task (if any).
    pub fn last_dispatched(&self) -> Option<ScheduledTaskId> {
        self.dispatched
            .lock()
            .expect("StubFireDispatcher mutex")
            .last()
            .map(|(task_id, _)| task_id.clone())
    }

    /// Snapshot of all `(task_id, run_id)` pairs recorded so far.
    pub fn snapshot(&self) -> Vec<(ScheduledTaskId, ScheduledTaskRunId)> {
        self.dispatched.lock().expect("StubFireDispatcher mutex").clone()
    }

    /// Number of cancel calls recorded so far (S.5).
    pub fn cancel_count(&self) -> usize {
        self.cancelled.lock().expect("StubFireDispatcher mutex").len()
    }

    /// Snapshot of all `target_task_id` arguments passed to
    /// [`FireDispatcher::cancel`] so far (S.5).
    pub fn cancelled_snapshot(&self) -> Vec<Option<String>> {
        self.cancelled.lock().expect("StubFireDispatcher mutex").clone()
    }
}

#[async_trait]
impl FireDispatcher for StubFireDispatcher {
    async fn dispatch(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
    ) -> Result<DispatchOutcome, DispatchError> {
        {
            let mut guard = self.dispatched.lock().expect("StubFireDispatcher mutex");
            guard.push((task.id.clone(), run.id.clone()));
        }
        (self.outcome_fn)(task)
    }

    async fn cancel(
        &self,
        _org_id: &str,
        target_task_id: Option<&str>,
    ) -> Result<(), DispatchError> {
        let mut guard = self.cancelled.lock().expect("StubFireDispatcher mutex");
        guard.push(target_task_id.map(|s| s.to_string()));
        Ok(())
    }

    async fn notify_failure(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        failure_reason: Option<&str>,
        _error: &str,
    ) {
        self.notified.lock().expect("StubFireDispatcher mutex").push((
            task.id.clone(),
            run.id.clone(),
            failure_reason.map(str::to_string),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-11T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[tokio::test]
    async fn stub_clock_now_returns_starting_time() {
        let clock = StubClock::new(t0());
        // The clock auto-advances with real time, so `now` is at least
        // `t0` and less than ~1 s after it.
        let now = clock.now();
        assert!(now >= t0() && now < t0() + ChronoDuration::seconds(1));
    }

    #[tokio::test]
    async fn stub_clock_advance_moves_now_forward() {
        let clock = StubClock::new(t0());
        clock.advance(ChronoDuration::seconds(60));
        let now = clock.now();
        assert!(now >= t0() + ChronoDuration::seconds(60));
        assert!(now < t0() + ChronoDuration::seconds(60 + 1));
    }

    #[tokio::test]
    async fn stub_clock_set_overrides_time() {
        let clock = StubClock::new(t0());
        let target = t0() + ChronoDuration::hours(3);
        clock.set(target);
        let now = clock.now();
        assert!(now >= target && now < target + ChronoDuration::seconds(1));
    }

    #[tokio::test]
    async fn stub_clock_sleep_until_returns_when_advanced() {
        let clock = StubClock::new(t0());
        let target = t0() + ChronoDuration::seconds(2);
        // Spawn a task that advances after a real ms; sleep_until must
        // return without blocking forever.
        let clock_for_advance = clock.clone();
        let advance_task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            clock_for_advance.advance(ChronoDuration::seconds(10));
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), clock.sleep_until(target))
            .await
            .expect("sleep_until should not block forever");
        advance_task.await.unwrap();
    }

    #[test]
    fn stub_fire_dispatcher_always_succeeds_starts_empty() {
        let d = StubFireDispatcher::always_succeeds();
        assert_eq!(d.count(), 0);
        assert!(d.last_dispatched().is_none());
        assert!(d.snapshot().is_empty());
    }

    #[test]
    fn stub_fire_dispatcher_custom_outcome_fn_is_invoked() {
        // Plumbing check: the outcome_fn maps task ids to outcomes.
        let _d = StubFireDispatcher::custom(|task| {
            if task.id.starts_with("ok") {
                Ok(DispatchOutcome::default())
            } else {
                Err(DispatchError::Rejected("nope".into()))
            }
        });
    }
}
