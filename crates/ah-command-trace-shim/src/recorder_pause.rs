// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! For how long the shim leaves a recorder alone that did not answer in time.
//!
//! A recorder that hangs keeps its socket, so every connection to it waits for
//! a timeout. Without a pause the traced program would pay that wait again at
//! every event it reports.
//!
//! @spec specs/Command-Execution-Tracing.md § "2. Fail-Open Connection Strategy"

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The first pause is this many times the wait that ran out, so a thread spends
/// at most about a tenth of its time waiting for a hung recorder.
const FIRST_PAUSE_FACTOR: u32 = 10;

/// No pause is longer: a recorder that works again must not stay unused.
const LONGEST_PAUSE_NS: u64 = 5 * 60 * 1_000_000_000;

/// One pause, shared by the threads of the process and inherited by a forked
/// child. Two threads that begin or end it at the same moment leave one of the
/// two results, either of which is valid.
///
/// Async-signal-safe: a hook that runs in a signal handler begins it too. Times
/// are those of `signal_safe::now_ns`, a clock that can be set.
pub(crate) struct RecorderPause {
    /// When it ends. 0: none.
    until_ns: AtomicU64,
    /// How long the next one lasts; 0 for the first.
    next_ns: AtomicU64,
}

impl RecorderPause {
    pub(crate) const fn new() -> Self {
        Self {
            until_ns: AtomicU64::new(0),
            next_ns: AtomicU64::new(0),
        }
    }

    /// Whether the recorder is to be left alone at `now_ns`. An end further
    /// away than any pause lasts means that the clock was set back.
    pub(crate) fn holds(&self, now_ns: u64) -> bool {
        let left = self.until_ns.load(Ordering::Relaxed).saturating_sub(now_ns);
        left != 0 && left <= LONGEST_PAUSE_NS
    }

    /// The recorder did nothing for `waited`. Each pause in a row is twice as
    /// long as the one before; a thread that ran into the same silence while
    /// one holds changes nothing.
    pub(crate) fn begin(&self, now_ns: u64, waited: Duration) {
        if self.holds(now_ns) {
            return;
        }
        let first = waited.saturating_mul(FIRST_PAUSE_FACTOR).as_nanos();
        let first = u64::try_from(first).unwrap_or(u64::MAX);
        let length = self.next_ns.load(Ordering::Relaxed).max(first).min(LONGEST_PAUSE_NS);
        self.next_ns.store(length * 2, Ordering::Relaxed);
        self.until_ns.store(now_ns.saturating_add(length), Ordering::Relaxed);
    }

    /// The recorder answered: a pause that holds ends, and the next one is a
    /// first one again.
    pub(crate) fn end(&self) {
        self.until_ns.store(0, Ordering::Relaxed);
        self.next_ns.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAITED: Duration = Duration::from_nanos(5);

    #[test]
    fn pauses_in_a_row_double_and_an_answer_starts_over() {
        let pause = RecorderPause::new();
        assert!(!pause.holds(0));
        pause.begin(100, WAITED);
        assert!(pause.holds(149));
        assert!(!pause.holds(150));
        pause.begin(200, WAITED);
        assert!(pause.holds(299));
        assert!(!pause.holds(300));
        pause.begin(310, WAITED);
        pause.end();
        assert!(!pause.holds(311));
        pause.begin(400, WAITED);
        assert!(pause.holds(449));
        assert!(!pause.holds(450));
    }

    #[test]
    fn a_second_thread_does_not_lengthen_a_pause_that_holds() {
        let pause = RecorderPause::new();
        pause.begin(100, WAITED);
        pause.begin(120, WAITED);
        assert!(!pause.holds(150));
        pause.begin(150, WAITED);
        assert!(!pause.holds(250));
    }

    #[test]
    fn no_pause_is_longer_than_the_longest() {
        let pause = RecorderPause::new();
        let mut now = 1;
        for _ in 0..80 {
            pause.begin(now, Duration::from_secs(10));
            assert!(pause.holds(now));
            now += LONGEST_PAUSE_NS;
            assert!(!pause.holds(now));
        }
    }

    #[test]
    fn a_clock_that_is_set_back_ends_the_pause() {
        let pause = RecorderPause::new();
        let now = 10 * LONGEST_PAUSE_NS;
        pause.begin(now, WAITED);
        assert!(pause.holds(now));
        assert!(!pause.holds(now - 2 * LONGEST_PAUSE_NS));
    }
}
