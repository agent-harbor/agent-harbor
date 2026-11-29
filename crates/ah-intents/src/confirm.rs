// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The timing rules of a confirmation from `os` (`specs/Intents.md` §
//! Deciding, "Asking"), as a state machine a surface drives with its own
//! clock: the confirm button takes no input for the first 500 ms, an
//! unanswered confirmation is cancelled after 60 s, and while one is open a
//! further intent from `os` is refused.
//!
//! Every method takes the time as an argument, so the rules are tested
//! without sleeping and the surface keeps its own event loop.

use std::time::{Duration, Instant};

/// How long the confirm button ignores input after the dialog is shown.
pub const ARMING_DELAY: Duration = Duration::from_millis(500);

/// How long an unanswered confirmation stays open before it is cancelled.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// What an answer to an open confirmation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Confirmed: the intent runs.
    Confirmed,
    /// Cancelled by the user (Cancel is the default).
    Cancelled,
    /// Not answered within [`ANSWER_TIMEOUT`]: cancelled.
    TimedOut,
    /// The confirm input arrived within [`ARMING_DELAY`] and was ignored; the
    /// confirmation stays open.
    Ignored,
}

/// Why a confirmation could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateRefusal {
    /// Another confirmation from `os` is open: the new intent is refused and
    /// logged, so a page cannot stack dialogs.
    Busy,
}

/// The confirmations from `os` of one surface: at most one open at a time.
#[derive(Debug, Default)]
pub struct OsConfirmationGate {
    shown_at: Option<Instant>,
}

impl OsConfirmationGate {
    /// A gate with no confirmation open.
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a confirmation shown at `now`, or refuse when one is open. A
    /// confirmation past its timeout no longer counts as open.
    pub fn open(&mut self, now: Instant) -> Result<(), GateRefusal> {
        if self.is_open(now) {
            return Err(GateRefusal::Busy);
        }
        self.shown_at = Some(now);
        Ok(())
    }

    /// Whether a confirmation is open at `now`.
    pub fn is_open(&self, now: Instant) -> bool {
        self.shown_at
            .is_some_and(|shown| now.saturating_duration_since(shown) < ANSWER_TIMEOUT)
    }

    /// Whether the open confirmation has timed out at `now`; the surface
    /// polls this and closes the dialog, which counts as a cancel.
    pub fn timed_out(&mut self, now: Instant) -> bool {
        match self.shown_at {
            Some(shown) if now.saturating_duration_since(shown) >= ANSWER_TIMEOUT => {
                self.shown_at = None;
                true
            }
            _ => false,
        }
    }

    /// The user pressed confirm at `now`.
    pub fn confirm(&mut self, now: Instant) -> Answer {
        let Some(shown) = self.shown_at else {
            return Answer::Cancelled;
        };
        let open_for = now.saturating_duration_since(shown);
        if open_for >= ANSWER_TIMEOUT {
            self.shown_at = None;
            return Answer::TimedOut;
        }
        if open_for < ARMING_DELAY {
            return Answer::Ignored;
        }
        self.shown_at = None;
        Answer::Confirmed
    }

    /// The user cancelled (or dismissed the dialog) at `now`.
    pub fn cancel(&mut self) -> Answer {
        self.shown_at = None;
        Answer::Cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_confirmation_is_refused_while_one_is_open() {
        let start = Instant::now();
        let mut gate = OsConfirmationGate::new();
        assert_eq!(gate.open(start), Ok(()));
        assert_eq!(
            gate.open(start + Duration::from_secs(1)),
            Err(GateRefusal::Busy)
        );
        assert_eq!(gate.cancel(), Answer::Cancelled);
        assert_eq!(gate.open(start + Duration::from_secs(2)), Ok(()));
    }

    #[test]
    fn confirm_is_ignored_for_the_first_500_ms() {
        let start = Instant::now();
        let mut gate = OsConfirmationGate::new();
        gate.open(start).unwrap();
        assert_eq!(
            gate.confirm(start + Duration::from_millis(499)),
            Answer::Ignored
        );
        assert!(gate.is_open(start + Duration::from_millis(499)));
        assert_eq!(gate.confirm(start + ARMING_DELAY), Answer::Confirmed);
        assert!(!gate.is_open(start + ARMING_DELAY));
    }

    #[test]
    fn an_unanswered_confirmation_times_out_after_60_s() {
        let start = Instant::now();
        let mut gate = OsConfirmationGate::new();
        gate.open(start).unwrap();
        assert!(!gate.timed_out(start + Duration::from_secs(59)));
        assert!(gate.timed_out(start + ANSWER_TIMEOUT));
        assert!(!gate.is_open(start + ANSWER_TIMEOUT));
        // A late confirm does not run the intent.
        gate.open(start).unwrap();
        assert_eq!(gate.confirm(start + ANSWER_TIMEOUT), Answer::TimedOut);
        // And a timed-out confirmation does not block the next one.
        gate.open(start).unwrap();
        assert_eq!(gate.open(start + ANSWER_TIMEOUT), Ok(()));
    }
}
