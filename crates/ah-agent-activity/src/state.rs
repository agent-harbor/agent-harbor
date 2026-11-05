// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session activity state (`specs/Session-Activity-States.md` § States):
//! one state per session, read from the same activity record as the safe
//! checkpoint (NI-AREQ1, LU-AREQ8).

use serde::{Deserialize, Serialize};

use crate::record::{ActivityRecord, Turn, Ui};
use crate::tracker::ActivityTracker;

/// The state a session is in. Exactly one holds at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// At its prompt, with no turn since it started.
    Idle,
    /// A turn is running.
    Working,
    /// The turn ended, and work that resumes the agent by itself runs.
    WaitingOnBackground,
    /// A question is open, or the turn ended with nothing running: the
    /// operator must act. The only state that needs input.
    WaitingOnOperator,
    /// The agent process exited.
    Ended,
}

impl SessionState {
    /// Whether the operator is needed: the "needs input" of NI-AREQ1.
    pub fn needs_input(self) -> bool {
        matches!(self, SessionState::WaitingOnOperator)
    }

    /// The state's name on the wire (`session.activity.state`).
    pub fn as_str(self) -> &'static str {
        match self {
            SessionState::Idle => "idle",
            SessionState::Working => "working",
            SessionState::WaitingOnBackground => "waiting_on_background",
            SessionState::WaitingOnOperator => "waiting_on_operator",
            SessionState::Ended => "ended",
        }
    }
}

/// The session's state, by the precedence of § States: ended, then a
/// question (whatever runs), then a running turn, then no turn yet, then a
/// turn end with or without self-resuming work.
pub fn session_state(tracker: &ActivityTracker) -> SessionState {
    let record = tracker.record();
    if tracker.exited() {
        return SessionState::Ended;
    }
    // A question, a permission prompt, a menu or a dialog waits on the
    // operator even while sub-agents run (NI-AREQ1, NI-OD4).
    if matches!(
        record.ui,
        Ui::Question | Ui::Permission | Ui::Menu(_) | Ui::Dialog(_)
    ) {
        return SessionState::WaitingOnOperator;
    }
    match record.turn {
        Turn::Running => SessionState::Working,
        Turn::Unobservable if !tracker.had_turn() => SessionState::Idle,
        // A turn that cannot be observed after the agent has had one is
        // read as running: nothing says it ended.
        Turn::Unobservable => SessionState::Working,
        Turn::Ended if has_self_resuming_work(record) => SessionState::WaitingOnBackground,
        Turn::Ended => SessionState::WaitingOnOperator,
    }
}

/// Whether the record holds work that resumes the agent by itself. A class
/// no signal observes reads as empty here (§ States: the inbox errs toward
/// showing a session), unlike the checkpoint, which reads it as not empty.
pub fn has_self_resuming_work(record: &ActivityRecord) -> bool {
    [
        &record.sub_agents,
        &record.tool_executions,
        &record.background,
        &record.watchers,
        &record.schedules,
        &record.queued_input,
    ]
    .iter()
    .any(|class| !class.items().is_empty())
}
