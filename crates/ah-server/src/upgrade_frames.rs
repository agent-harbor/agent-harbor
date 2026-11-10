// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a session's runner last told the daemon about an agent upgrade
//! (`specs/Live-Upgrades.md` § Stop and resume, steps 1 and 2): its answer to
//! `PrepareUpgrade` (fenced, or aborted and why) and its `RunnerReplacing`
//! fence. The recording aggregator notes them as the frames arrive on the
//! recorder's control connection; the daemon's upgrade driver reads them.
//!
//! Only the latest of each is kept per session, and [`UpgradeFrames::expect_answer`]
//! clears the previous answer when the driver sends a new request, so an old
//! answer is never read as the new one's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_core::task_manager_wire::{RunnerReplacingPayload, UpgradePreparedPayload};

/// What one session's runner reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionUpgradeFrames {
    /// The answer to the last `PrepareUpgrade`, once it came.
    pub prepared: Option<UpgradePreparedPayload>,
    /// The last fence the runner announced.
    pub replacing: Option<RunnerReplacingPayload>,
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

    /// A `PrepareUpgrade` was sent to `session_id`: forget the last answer.
    pub fn expect_answer(&self, session_id: &str) {
        if let Some(frames) = self.lock().get_mut(session_id) {
            frames.prepared = None;
        }
    }

    /// The runner answered `PrepareUpgrade`.
    pub fn note_prepared(&self, session_id: &str, payload: UpgradePreparedPayload) {
        self.lock().entry(session_id.to_string()).or_default().prepared = Some(payload);
    }

    /// The runner announced its fence.
    pub fn note_replacing(&self, session_id: &str, payload: RunnerReplacingPayload) {
        self.lock().entry(session_id.to_string()).or_default().replacing = Some(payload);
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

    /// An answer is kept per session, a new request clears the last answer
    /// (and not the fence), and a forgotten session reports nothing.
    #[test]
    fn answers_are_kept_per_session_and_cleared_by_a_new_request() {
        let frames = UpgradeFrames::default();
        assert_eq!(frames.get("a"), None);
        frames.note_prepared("a", UpgradePreparedPayload::fenced());
        frames.note_replacing("a", RunnerReplacingPayload::upgrade(1, "1", "2"));
        frames.note_prepared("b", UpgradePreparedPayload::aborted("input"));
        assert_eq!(
            frames.get("a").and_then(|f| f.prepared),
            Some(UpgradePreparedPayload::fenced())
        );
        frames.expect_answer("a");
        let a = frames.get("a").expect("a is known");
        assert_eq!(a.prepared, None);
        assert!(a.replacing.is_some(), "the fence is not an answer");
        assert_eq!(
            frames.get("b").and_then(|f| f.prepared),
            Some(UpgradePreparedPayload::aborted("input"))
        );
        frames.forget("b");
        assert_eq!(frames.get("b"), None);
    }
}
