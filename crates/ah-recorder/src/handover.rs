// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mark of a runner that is stopping its agent to be replaced
//! (`specs/Live-Upgrades.md` § Stop and resume, step 3): "the agent's exit
//! after `RunnerReplacing` is **not** the session's exit".
//!
//! The runner's upgrade driver [`HandoverSignal::arm`]s it before it types the
//! agent's quit. The recorder reads it when the agent's process ends: an armed
//! signal makes that end the hand-over, so the recorder tells no follower the
//! session ended, closes the recording and releases the session socket without
//! removing it, for the successor to bind.
//!
//! Only the exit that the runner's own quit (or its own retirement of the
//! tree, [`crate::passthrough_recorder::PassthroughRecorderShutdown::retire_for_handover`])
//! causes is the hand-over. Any other request to end the session that reaches
//! the recorder after the fence (a Stop, a termination signal, the daemon going
//! away) [`HandoverSignal::cancel`]s it, for good: the session then ends
//! normally and no new runner is started.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const IDLE: u8 = 0;
const ARMED: u8 = 1;
const CANCELLED: u8 = 2;
/// A new runner that has not confirmed its resume: its agent's exit is a failed
/// resume, which hands the session back, and not the session's end.
const PROVISIONAL: u8 = 3;

/// Shared between the upgrade driver and the recorder.
#[derive(Debug, Default)]
pub struct HandoverSignal {
    state: AtomicU8,
}

impl HandoverSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The agent's next exit is the hand-over. A signal that was cancelled
    /// stays cancelled.
    pub fn arm(&self) {
        let _ = self.state.compare_exchange(IDLE, ARMED, Ordering::SeqCst, Ordering::SeqCst);
        let _ = self
            .state
            .compare_exchange(PROVISIONAL, ARMED, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// A runner that adopted a session arms the signal until its resume is
    /// confirmed ([`Self::confirm`]): until then the agent's exit is the failed
    /// resume of an upgrade (the old runner takes the session back,
    /// `specs/Live-Upgrades.md` § Failure and rollback), not the session's end.
    /// A cancelled signal stays cancelled.
    pub fn arm_until_confirmed(&self) {
        let _ = self
            .state
            .compare_exchange(IDLE, PROVISIONAL, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// The resume is confirmed: the agent's exit is the session's again, unless
    /// the runner has armed the hand-over of a next upgrade since.
    pub fn confirm(&self) {
        let _ = self
            .state
            .compare_exchange(PROVISIONAL, IDLE, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Whether this runner has not confirmed its resume yet and has armed no
    /// hand-over of its own: its agent's exit is a stand-down.
    pub fn is_unconfirmed(&self) -> bool {
        self.state.load(Ordering::SeqCst) == PROVISIONAL
    }

    /// Someone other than the runner asked the session to end: the exit that
    /// follows is the session's, and a signal armed later does not arm.
    pub fn cancel(&self) {
        self.state.store(CANCELLED, Ordering::SeqCst);
    }

    /// Whether the agent's exit is the hand-over.
    pub fn is_armed(&self) -> bool {
        matches!(self.state.load(Ordering::SeqCst), ARMED | PROVISIONAL)
    }

    /// Whether the hand-over was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::SeqCst) == CANCELLED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An adopting runner is armed until its resume is confirmed, and its
    /// agent's exit is then the session's again; a Stop cancels the
    /// provisional arm as it does the real one; a quit's arm outlives the
    /// confirmation.
    #[test]
    fn an_adopting_runner_is_armed_only_until_its_resume_is_confirmed() {
        let signal = HandoverSignal::new();
        signal.arm_until_confirmed();
        assert!(signal.is_armed() && signal.is_unconfirmed());
        signal.confirm();
        assert!(!signal.is_armed() && !signal.is_unconfirmed());

        let stopped = HandoverSignal::new();
        stopped.arm_until_confirmed();
        stopped.cancel();
        assert!(!stopped.is_armed(), "a Stop ends the session normally");

        let quitting = HandoverSignal::new();
        quitting.arm_until_confirmed();
        quitting.arm();
        quitting.confirm();
        assert!(
            quitting.is_armed() && !quitting.is_unconfirmed(),
            "the hand-over of a next upgrade stays armed"
        );
    }

    #[test]
    fn a_cancelled_hand_over_is_never_armed_and_a_cancel_disarms() {
        let signal = HandoverSignal::new();
        assert!(!signal.is_armed() && !signal.is_cancelled());
        signal.arm();
        assert!(signal.is_armed());
        signal.cancel();
        assert!(!signal.is_armed() && signal.is_cancelled());
        signal.arm();
        assert!(!signal.is_armed(), "a cancelled hand-over stays cancelled");

        let early = HandoverSignal::new();
        early.cancel();
        early.arm();
        assert!(!early.is_armed());
    }
}
