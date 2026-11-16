// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Paces the live viewer's frames.
//!
//! A full-screen render costs tens of milliseconds, while an agent's output
//! arrives in chunks every few milliseconds. Drawing one frame per chunk makes
//! the loop render-bound: it falls behind the agent, and what it has not yet
//! handled (the agent's exit among it) waits behind the frames. The pacer
//! makes the loop draw at most one frame per interval, of whatever has
//! arrived by then, and tells it when the owed frame falls due so it can
//! sleep until then while it takes more events.
//!
//! The interval runs from the end of the last frame ([`FramePacer::drawn`]),
//! not its start: a render slower than the interval would otherwise leave the
//! next frame due the moment it returns, and the loop would draw once per
//! event again. Measured from the end, the loop always has a full interval
//! for events between two frames, however slow a frame is.

use std::time::{Duration, Instant};

/// Rate limiter for redraws: at most one frame per `interval`.
#[derive(Debug)]
pub struct FramePacer {
    interval: Duration,
    last_frame: Option<Instant>,
    owed: bool,
}

impl FramePacer {
    /// A pacer that allows a frame every `interval`; the first is immediate.
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_frame: None,
            owed: false,
        }
    }

    /// Something changed that a frame should show.
    pub fn request(&mut self) {
        self.owed = true;
    }

    /// When the owed frame falls due; `None` when nothing is owed.
    pub fn due_at(&self) -> Option<Instant> {
        self.owed
            .then(|| self.last_frame.map_or_else(Instant::now, |at| at + self.interval))
    }

    /// Whether a frame is owed and `now` is past its due time. When it is, the
    /// frame counts as drawn: the caller draws it, then reports when it
    /// finished with [`drawn`](Self::drawn).
    pub fn take_if_due(&mut self, now: Instant) -> bool {
        let due =
            self.owed && self.last_frame.is_none_or(|at| now.duration_since(at) >= self.interval);
        if due {
            self.owed = false;
            self.last_frame = Some(now);
        }
        due
    }

    /// The frame [`take_if_due`](Self::take_if_due) handed out finished at
    /// `now`: the next one falls due an interval later.
    pub fn drawn(&mut self, now: Instant) {
        self.last_frame = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_of_requests_draws_one_frame_per_interval() {
        let interval = Duration::from_millis(33);
        let mut pacer = FramePacer::new(interval);
        let start = Instant::now();
        let mut frames = 0;
        // 1,000 requests, one per millisecond: a second of output.
        for ms in 0..1_000u64 {
            pacer.request();
            if pacer.take_if_due(start + Duration::from_millis(ms)) {
                frames += 1;
            }
        }
        assert!(
            frames <= 31,
            "{frames} frames in one second at a 33 ms interval"
        );
        assert!(
            frames >= 29,
            "{frames} frames: the pacer must not starve the screen"
        );
    }

    #[test]
    fn nothing_is_owed_until_requested_and_the_first_frame_is_immediate() {
        let mut pacer = FramePacer::new(Duration::from_millis(33));
        assert_eq!(pacer.due_at(), None);
        assert!(!pacer.take_if_due(Instant::now()));
        pacer.request();
        assert!(pacer.take_if_due(Instant::now()));
        assert_eq!(pacer.due_at(), None);
    }

    #[test]
    fn a_deferred_frame_falls_due_one_interval_after_the_last() {
        let interval = Duration::from_millis(33);
        let mut pacer = FramePacer::new(interval);
        let t0 = Instant::now();
        pacer.request();
        assert!(pacer.take_if_due(t0));
        pacer.request();
        assert!(!pacer.take_if_due(t0 + Duration::from_millis(5)));
        assert_eq!(pacer.due_at(), Some(t0 + interval));
        assert!(pacer.take_if_due(t0 + interval));
    }

    /// A frame that takes longer to draw than the interval leaves the loop a
    /// whole interval for events before the next one: measured from its
    /// start, the next frame would be due as soon as it returned.
    #[test]
    fn the_interval_runs_from_the_end_of_a_slow_frame() {
        let interval = Duration::from_millis(33);
        let render = Duration::from_millis(50);
        let mut pacer = FramePacer::new(interval);
        let t0 = Instant::now();
        pacer.request();
        assert!(pacer.take_if_due(t0));
        pacer.drawn(t0 + render);
        // The next event, just after the slow frame returned.
        pacer.request();
        assert!(!pacer.take_if_due(t0 + render + Duration::from_millis(1)));
        assert_eq!(pacer.due_at(), Some(t0 + render + interval));
        assert!(pacer.take_if_due(t0 + render + interval));
    }
}
