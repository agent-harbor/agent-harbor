// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When the recorder's fusion flush runs (RA-M4, AD-AREQ9 R6).
//!
//! The flush is one step of the live loop that does several jobs: it flushes
//! the fusion buffer's timed-out items, drives the state feed's clock, lets a
//! Codex turn settle, and drains the native attribution log. Work for it comes
//! from the loop's own events, which are followed within the seconds the
//! jobs' timeouts last, and from threads that tell the loop nothing (the
//! watcher following the transcript, the attribution log).
//!
//! So it runs at its old pace of one a second while anything may be pending
//! — after any event but the loop's own timers, while the tracker holds a
//! deadline, and exactly at a settle candidate's deadline — and every
//! [`IDLE_EVERY`] otherwise, which is slow enough to cost nothing and quick
//! enough that what only a silent thread can bring (a transcript followed)
//! is noticed within seconds. It is never switched off, so a job that was
//! not thought of here is only ever late by that, never lost.

use std::time::{Duration, Instant};

/// The pace while something may be pending.
pub const ACTIVE_EVERY: Duration = Duration::from_secs(1);

/// The pace while the loop has been left alone for [`ACTIVE_WINDOW`].
pub const IDLE_EVERY: Duration = Duration::from_secs(5);

/// How long after an event the flush keeps its fast pace: longer than the
/// fusion buffer's correlation timeout (5 s) and a turn's settle time.
pub const ACTIVE_WINDOW: Duration = Duration::from_secs(30);

/// The flush's schedule.
#[derive(Debug, Clone, Copy)]
pub struct FusionSchedule {
    last_event: Instant,
    last_look: Instant,
}

impl FusionSchedule {
    /// A schedule for a loop that starts at `now`.
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self {
            last_event: now,
            last_look: now,
        }
    }

    /// The loop woke for something other than its own timers.
    pub fn event(&mut self, now: Instant) {
        self.last_event = now;
    }

    /// The flush ran.
    pub fn looked(&mut self, now: Instant) {
        self.last_look = now;
    }

    /// When the flush runs next. `tasks_pending`: the activity tracker holds
    /// a deadline. `settle`: the instant a Codex turn settles, if one is
    /// being timed.
    #[must_use]
    pub fn next_look(&self, now: Instant, tasks_pending: bool, settle: Option<Instant>) -> Instant {
        let active =
            tasks_pending || now.saturating_duration_since(self.last_event) < ACTIVE_WINDOW;
        let every = if active { ACTIVE_EVERY } else { IDLE_EVERY };
        let due = self.last_look + every;
        settle.map_or(due, |at| due.min(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// A loop left alone flushes every few seconds, not every second.
    #[test]
    fn an_idle_loop_flushes_at_the_slow_pace() {
        let start = Instant::now();
        let mut schedule = FusionSchedule::new(start);
        let mut now = start + ACTIVE_WINDOW + secs(1);
        schedule.looked(now);
        assert_eq!(schedule.next_look(now, false, None), now + IDLE_EVERY);
        now += IDLE_EVERY;
        schedule.looked(now);
        assert_eq!(schedule.next_look(now, false, None), now + IDLE_EVERY);
    }

    /// An event brings the fast pace back at once and it lasts the window.
    #[test]
    fn an_event_restores_the_fast_pace_for_the_window() {
        let start = Instant::now();
        let mut schedule = FusionSchedule::new(start);
        let idle = start + ACTIVE_WINDOW + secs(10);
        schedule.looked(idle);
        schedule.event(idle + secs(2));
        // The next flush is a second after the last one, not five.
        assert_eq!(
            schedule.next_look(idle + secs(2), false, None),
            idle + ACTIVE_EVERY
        );
        // Inside the window the pace stays fast; past it, slow.
        let inside = idle + secs(2) + ACTIVE_WINDOW - secs(1);
        schedule.looked(inside);
        assert_eq!(
            schedule.next_look(inside, false, None),
            inside + ACTIVE_EVERY
        );
        let past = idle + secs(2) + ACTIVE_WINDOW;
        schedule.looked(past);
        assert_eq!(schedule.next_look(past, false, None), past + IDLE_EVERY);
    }

    /// A loop that is just starting is active: the first events are not
    /// waited for.
    #[test]
    fn a_new_loop_is_active() {
        let start = Instant::now();
        let schedule = FusionSchedule::new(start);
        assert_eq!(schedule.next_look(start, false, None), start + ACTIVE_EVERY);
    }

    /// A tracker deadline keeps the pace fast however long the loop was quiet.
    #[test]
    fn a_pending_task_keeps_the_fast_pace() {
        let start = Instant::now();
        let mut schedule = FusionSchedule::new(start);
        let late = start + ACTIVE_WINDOW * 4;
        schedule.looked(late);
        assert_eq!(schedule.next_look(late, true, None), late + ACTIVE_EVERY);
    }

    /// A turn that settles is flushed at that instant, not at the next beat.
    #[test]
    fn a_settle_candidate_is_met_exactly() {
        let start = Instant::now();
        let mut schedule = FusionSchedule::new(start);
        let late = start + ACTIVE_WINDOW * 4;
        schedule.looked(late);
        let settle = late + Duration::from_millis(1500);
        assert_eq!(schedule.next_look(late, false, Some(settle)), settle);
        // One further than the pace is not waited for.
        let far = late + secs(60);
        assert_eq!(
            schedule.next_look(late, false, Some(far)),
            late + IDLE_EVERY
        );
    }
}
