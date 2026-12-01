// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When each session's runner last confirmed its safe-checkpoint report
//! (`specs/Live-Upgrades.md` § Safe checkpoint; `specs/Auto-Daemonization.md`
//! § Work that runs once per host, R1).
//!
//! A runner repeats an unchanged `session.activity.checkpoint` report every
//! [`ah_agent_activity::HEARTBEAT_MS`] so that a reader can tell a quiet
//! runner from a silent one ([`ah_agent_activity::CheckpointReport::reached`]
//! distrusts a report older than [`ah_agent_activity::STALE_AFTER_MS`]). Each
//! repetition used to be appended to the session's recording, and every
//! append is a durable write of the daemon's database: an idle host paid one
//! commit per session every 15 s for a fact that only says "still the same".
//!
//! The daemon's recording aggregator now persists a report only when its
//! content changes (and each session's latest one at shutdown), and notes the
//! time of every repetition here instead. The REST layer lays that time over
//! the recording's `checkpoint_reported_at` on session list and detail
//! responses, so the report stays fresh for as long as the runner repeats it.
//!
//! The liveness is in memory only: it describes this daemon process. A
//! restarted daemon reads the latest report from the recording (persisted on
//! change and at shutdown) until the runner's next repetition arrives.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use ah_rest_api_contract::Session;
use ah_rest_api_contract::types::SessionActivity;

/// The shared map from a session to the time (the runner's epoch
/// milliseconds, as stamped on the event) of its latest checkpoint report.
/// Cheap to clone; every clone is the same map. The default map is empty and
/// stays so unless an aggregator notes reports in it.
#[derive(Debug, Clone, Default)]
pub struct CheckpointLiveness {
    reported_at: Arc<Mutex<HashMap<String, u64>>>,
}

impl CheckpointLiveness {
    /// `session_id`'s runner reported its checkpoint at `reported_at`. An
    /// earlier time than one already noted is ignored, so reports that race
    /// on two connections never move the time back.
    pub fn note(&self, session_id: &str, reported_at: u64) {
        let mut map = self.lock();
        match map.get_mut(session_id) {
            Some(latest) => *latest = (*latest).max(reported_at),
            None => {
                map.insert(session_id.to_string(), reported_at);
            }
        }
    }

    /// The latest report time noted for `session_id`.
    #[must_use]
    pub fn reported_at(&self, session_id: &str) -> Option<u64> {
        self.lock().get(session_id).copied()
    }

    /// `session_id` has ended: its runner reports nothing more, and what the
    /// recording holds is the whole truth.
    pub fn forget(&self, session_id: &str) {
        self.lock().remove(session_id);
    }

    /// Lay each session's noted report time over the one its recording
    /// holds, when it is later. Only a session whose recording holds a report
    /// (`checkpoint_blockers` is set) is touched: a repetition never stands in
    /// for a report the reader has not seen.
    pub fn attach(&self, sessions: &mut [Session]) {
        let map = self.lock();
        for session in sessions {
            freshen(&mut session.activity, map.get(&session.id).copied());
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, u64>> {
        // A panic while holding the lock leaves a map that is still a valid
        // map of times: keep using it.
        self.reported_at.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Lay `noted` over `activity`'s recorded report time when it is later and
/// the recording holds a report at all.
fn freshen(activity: &mut SessionActivity, noted: Option<u64>) {
    let Some(noted) = noted else {
        return;
    };
    if activity.checkpoint_blockers.is_none() {
        return;
    }
    if activity.checkpoint_reported_at.is_none_or(|recorded| recorded < noted) {
        activity.checkpoint_reported_at = Some(noted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(blockers: Option<Vec<String>>, reported_at: Option<u64>) -> SessionActivity {
        SessionActivity {
            checkpoint_blockers: blockers,
            checkpoint_reported_at: reported_at,
            ..SessionActivity::default()
        }
    }

    #[test]
    fn a_noted_repetition_freshens_a_recorded_report_and_never_moves_it_back() {
        let liveness = CheckpointLiveness::default();
        liveness.note("s", 60_000);
        liveness.note("s", 30_000);
        assert_eq!(liveness.reported_at("s"), Some(60_000));

        liveness.note("newer", 75_000);
        liveness.note("unreported", 75_000);
        let mut recorded = activity(Some(Vec::new()), Some(15_000));
        freshen(&mut recorded, liveness.reported_at("s"));
        assert_eq!(recorded.checkpoint_reported_at, Some(60_000));
        // A recording newer than the note keeps its own time.
        let mut newer = activity(Some(Vec::new()), Some(90_000));
        freshen(&mut newer, liveness.reported_at("newer"));
        assert_eq!(newer.checkpoint_reported_at, Some(90_000));
        // A session whose recording holds no report is not given one.
        let mut unreported = activity(None, None);
        freshen(&mut unreported, liveness.reported_at("unreported"));
        assert_eq!(unreported.checkpoint_reported_at, None);

        liveness.forget("s");
        assert_eq!(liveness.reported_at("s"), None);
    }
}
