// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a session's runner last told the daemon about an agent upgrade
//! (`specs/Live-Upgrades.md` § Stop and resume, steps 1 and 2): its answer to
//! `PrepareUpgrade` (fenced, or aborted and why) and its `RunnerReplacing`
//! fence. The recording aggregator notes them as the frames arrive on the
//! recorder's control connection; the daemon's upgrade driver reads them.
//!
//! Only the latest of each is kept per session, and a session's entry is
//! dropped when the session ends ([`UpgradeFrames::forget`], called by the
//! aggregator at a terminal status and at the disconnected-recorder marker),
//! so the map does not grow with the sessions a daemon has seen.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_core::task_manager_wire::{
    RunnerReplacingPayload, UpgradePrepareOutcome, UpgradePreparedPayload,
};

/// The abort reason that is not a failure: input reached the agent before the
/// fence, and the runner, which waits for its next checkpoint, answers again
/// when it fences (`specs/Live-Upgrades.md` § Stop and resume, step 2). The
/// runner's own constant is `ah_tui::runner_upgrade::ABORT_INPUT`; this crate
/// does not depend on the TUI, and the two are checked against each other in
/// that crate's tests.
pub const ABORT_RETRIED_BY_RUNNER: &str = "input";

/// What one session's runner reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionUpgradeFrames {
    /// The answer to the last `PrepareUpgrade`, once it came.
    pub prepared: Option<UpgradePreparedPayload>,
    /// The last fence the runner announced.
    pub replacing: Option<RunnerReplacingPayload>,
    /// The reason of the last rollback the daemon accepted
    /// (`session.upgrade.rolled_back`): the upgrade failed and the session runs
    /// on the version it left, which the session shows as a failure until a new
    /// request or a fence clears it.
    pub rolled_back: Option<String>,
}

/// The frames of every session, shared by clone.
#[derive(Clone, Debug, Default)]
pub struct UpgradeFrames {
    sessions: Arc<Mutex<HashMap<String, SessionUpgradeFrames>>>,
}

impl UpgradeFrames {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionUpgradeFrames>> {
        self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The runner answered `PrepareUpgrade`.
    pub fn note_prepared(&self, session_id: &str, payload: UpgradePreparedPayload) {
        let mut sessions = self.lock();
        let frames = sessions.entry(session_id.to_string()).or_default();
        if payload.outcome() == UpgradePrepareOutcome::Aborted {
            // The transition did not go on (an abort after the fence is
            // answered `aborted` again): the fence the runner announced is
            // over.
            frames.replacing = None;
        }
        frames.prepared = Some(payload);
    }

    /// The runner announced its fence.
    pub fn note_replacing(&self, session_id: &str, payload: RunnerReplacingPayload) {
        let mut sessions = self.lock();
        let frames = sessions.entry(session_id.to_string()).or_default();
        frames.replacing = Some(payload);
        // A new fence is a new attempt: what the last one left is stale.
        frames.rolled_back = None;
    }

    /// The daemon accepted the runner's `session.upgrade.rolled_back`: the
    /// transition is over, and it failed with `reason`
    /// (`specs/Live-Upgrades.md` § Failure and rollback, "No retry").
    pub fn note_rolled_back(&self, session_id: &str, reason: &str) {
        let mut sessions = self.lock();
        let frames = sessions.entry(session_id.to_string()).or_default();
        frames.replacing = None;
        frames.rolled_back = Some(
            if reason.is_empty() {
                "rolled-back"
            } else {
                reason
            }
            .to_string(),
        );
    }

    /// The daemon asked `session_id`'s runner to prepare an upgrade: what the
    /// last request's answer left is stale, so a failure it recorded is not
    /// shown for this one (`specs/Live-Upgrades.md` § Stop and resume, "What
    /// the daemon does with the runner's frames"). The announced fence stays:
    /// a request does not end one.
    pub fn note_requested(&self, session_id: &str) {
        if let Some(frames) = self.lock().get_mut(session_id) {
            frames.prepared = None;
            frames.rolled_back = None;
        }
    }

    /// Why the last preparation for `session_id` aborted, when it is a failure
    /// to show: an abort other than the one for input (which the runner retries
    /// at its next checkpoint, so the session is still waiting), while no fence
    /// of the session stands.
    pub fn failure(&self, session_id: &str) -> Option<String> {
        let sessions = self.lock();
        let frames = sessions.get(session_id)?;
        if let Some(reason) = &frames.rolled_back {
            return Some(reason.clone());
        }
        let prepared = frames.prepared.as_ref()?;
        if prepared.outcome() != UpgradePrepareOutcome::Aborted || frames.replacing.is_some() {
            return None;
        }
        let reason = prepared.detail_text();
        (reason != ABORT_RETRIED_BY_RUNNER).then_some(reason)
    }

    /// What `session_id`'s runner reported, if anything.
    pub fn get(&self, session_id: &str) -> Option<SessionUpgradeFrames> {
        self.lock().get(session_id).cloned()
    }

    /// Forget a session that ended.
    pub fn forget(&self, session_id: &str) {
        self.lock().remove(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer is kept per session, and a forgotten session reports nothing.
    #[test]
    fn answers_are_kept_per_session_and_a_forgotten_session_reports_nothing() {
        let frames = UpgradeFrames::default();
        assert_eq!(frames.get("a"), None);
        frames.note_prepared("a", UpgradePreparedPayload::fenced());
        frames.note_replacing("a", RunnerReplacingPayload::upgrade(1, "1", "2"));
        frames.note_prepared("b", UpgradePreparedPayload::aborted("input"));
        assert_eq!(
            frames.get("a").and_then(|f| f.prepared),
            Some(UpgradePreparedPayload::fenced())
        );
        assert!(frames.get("a").is_some_and(|a| a.replacing.is_some()));
        assert_eq!(
            frames.get("b").and_then(|f| f.prepared),
            Some(UpgradePreparedPayload::aborted("input"))
        );
        frames.forget("b");
        assert_eq!(frames.get("b"), None);
    }

    /// An aborted answer ends the fence the runner announced: the transition
    /// did not go on, so the daemon must not read the session as replacing.
    #[test]
    fn an_aborted_answer_clears_the_announced_fence() {
        let frames = UpgradeFrames::default();
        frames.note_prepared("a", UpgradePreparedPayload::fenced());
        frames.note_replacing("a", RunnerReplacingPayload::upgrade(1, "1", "2"));
        assert!(frames.get("a").is_some_and(|f| f.replacing.is_some()));
        frames.note_prepared("a", UpgradePreparedPayload::aborted("composer-not-cleared"));
        let a = frames.get("a").expect("a is known");
        assert_eq!(a.replacing, None, "the fence is over");
        assert_eq!(
            a.prepared,
            Some(UpgradePreparedPayload::aborted("composer-not-cleared"))
        );
    }

    /// A rollback is a failure to show, with its reason, until a new request or
    /// a fence clears it.
    #[test]
    fn a_rollback_is_a_failure_until_a_new_request_or_fence() {
        let frames = UpgradeFrames::default();
        frames.note_prepared("a", UpgradePreparedPayload::fenced());
        frames.note_replacing("a", RunnerReplacingPayload::upgrade(1, "1", "2"));
        frames.note_rolled_back("a", "successor-exited");
        assert_eq!(frames.failure("a").as_deref(), Some("successor-exited"));
        assert_eq!(
            frames.get("a").and_then(|f| f.replacing),
            None,
            "the fence is over"
        );
        frames.note_requested("a");
        assert_eq!(frames.failure("a"), None, "a new request clears it");
        frames.note_rolled_back("a", "");
        assert_eq!(frames.failure("a").as_deref(), Some("rolled-back"));
        frames.note_replacing("a", RunnerReplacingPayload::upgrade(3, "1", "2"));
        assert_eq!(frames.failure("a"), None, "a fence clears it");
    }

    /// An abort is a failure to show, except the one for input, which the
    /// runner retries; a fence, a new request and the session's end clear it.
    #[test]
    fn an_abort_is_a_failure_unless_the_runner_retries_it() {
        let frames = UpgradeFrames::default();
        assert_eq!(frames.failure("a"), None);
        frames.note_prepared(
            "a",
            UpgradePreparedPayload::aborted(ABORT_RETRIED_BY_RUNNER),
        );
        assert_eq!(frames.failure("a"), None, "input is the runner's own retry");
        frames.note_prepared("a", UpgradePreparedPayload::aborted("quit-unknown"));
        assert_eq!(frames.failure("a").as_deref(), Some("quit-unknown"));
        frames.note_requested("a");
        assert_eq!(frames.failure("a"), None, "a new request clears it");
        frames.note_prepared("a", UpgradePreparedPayload::aborted("copy-failed"));
        frames.note_replacing("a", RunnerReplacingPayload::upgrade(1, "1", "2"));
        assert_eq!(frames.failure("a"), None, "a fence supersedes it");
        frames.note_prepared("a", UpgradePreparedPayload::aborted("copy-failed"));
        assert_eq!(frames.failure("a").as_deref(), Some("copy-failed"));
        frames.forget("a");
        assert_eq!(frames.failure("a"), None, "the session ended");
    }
}
