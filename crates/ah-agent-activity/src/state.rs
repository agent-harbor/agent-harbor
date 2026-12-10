// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session activity state (`specs/Session-Activity-States.md` § States):
//! one state per session, read from the same activity record as the safe
//! checkpoint (NI-AREQ1, LU-AREQ8).

use serde::{Deserialize, Serialize};

use crate::record::{ActivityRecord, Turn, Ui};
use crate::tracker::{ActivityTracker, ParkKind};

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
    /// The agent process exited. Read alone, an exit of one execution: the
    /// REST server replaces it with the session's own state once the final
    /// status that follows it arrives (§ States).
    Ended,
    /// The session was stopped deliberately (status `stopped`) and no wait
    /// for the operator is open. Never published by a recorder: the REST
    /// server projects it from the session's status (`state_source:
    /// session-status`; § A stop or a lost execution does not end a session).
    Stopped,
    /// The session's execution was lost without anyone deciding it (status
    /// `interrupted`) and no wait for the operator is open. Like
    /// [`SessionState::Stopped`], projected by the REST server from the
    /// session's status, never published by a recorder.
    Interrupted,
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
            SessionState::Stopped => "stopped",
            SessionState::Interrupted => "interrupted",
        }
    }
}

/// The session's state, by the precedence of § States: a question (whatever
/// runs, and after the agent exited), then ended, then a running turn, then
/// no turn yet, then a turn end with or without self-resuming work.
pub fn session_state(tracker: &ActivityTracker) -> SessionState {
    let record = tracker.record();
    // A question, a permission prompt, a menu or a dialog waits on the
    // operator even while sub-agents run (NI-AREQ1, NI-OD4), and outlives
    // the agent's exit until it is answered or dismissed (operator decision,
    // 2026-11-10; § A question outlives its agent).
    if question_open(record) {
        return SessionState::WaitingOnOperator;
    }
    // An expired login is a wait of the same kind: no work the agent resumes
    // by itself can succeed without a login, and the agent's exit does not
    // renew it (NI-AREQ3; § An expired login).
    if tracker.login_expired() {
        return SessionState::WaitingOnOperator;
    }
    if tracker.exited() {
        return SessionState::Ended;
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

/// What decided a published state (`activity.state_source`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateSource {
    /// Claude Code's hooks and its transcript task ledger.
    ClaudeTaskLedger,
    /// The turn-end hook of an agent with no sub-agent report.
    TurnEndHook,
}

impl StateSource {
    /// The source's name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            StateSource::ClaudeTaskLedger => "claude-task-ledger",
            StateSource::TurnEndHook => "turn-end-hook",
        }
    }
}

/// The source named when an open question decides the state.
pub const NATIVE_QUESTION_SOURCE: &str = "native-question";

/// The `reason` of a `waiting_on_operator` the agent's expired login decides
/// (NI-AREQ3; § An expired login). It is also the inbox item's `kind`.
pub const LOGIN_EXPIRED_REASON: &str = "login_expired";

/// The observation name of a published state.
pub const STATE_EVENT: &str = "session.activity.state";

/// What the recorder emits after an observation ([`StatePublisher::observe`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StateUpdate {
    /// The `session.activity.state` payload, when the state, its counts or
    /// its unobservable classes changed.
    pub payload: Option<serde_json::Value>,
    /// Emit the park (`SessionAwaitingInput`) now: the state has been
    /// `waiting_on_operator`, on a turn end, for the quiet period, or on an
    /// expired login, which parks at once.
    pub park: bool,
    /// The kind of the park [`StateUpdate::park`] asks for, set with it:
    /// [`ParkKind::TurnEnded`] or [`ParkKind::LoginExpired`]. The recorder
    /// emits it as the park's `SessionAwaitingInputKind` refinement.
    pub park_kind: Option<ParkKind>,
    /// Emit `SessionResumed`: a park was emitted and the state has left
    /// `waiting_on_operator`, so the park no longer holds.
    pub resume: bool,
}

/// The six classes of the record, by their names on the wire.
fn classes(record: &ActivityRecord) -> [(&'static str, &crate::record::Observed); 6] {
    [
        ("sub_agents", &record.sub_agents),
        ("tool_executions", &record.tool_executions),
        ("background", &record.background),
        ("watchers", &record.watchers),
        ("schedules", &record.schedules),
        ("queued_input", &record.queued_input),
    ]
}

/// Turns a session's tracker into what the recorder publishes
/// (`specs/Session-Activity-States.md` § Where the state is computed and how
/// it travels): a `session.activity.state` payload on every change, the
/// turn-end park only once `waiting_on_operator` has held for the quiet
/// period ([`crate::QUIET_PERIOD_MS`]), and a resume when a parked session
/// leaves that state.
#[derive(Clone, Debug)]
pub struct StatePublisher {
    source: StateSource,
    /// The last published state, with its start, counts, unobservable
    /// classes and reason; `None` before the first observation.
    last: Option<(
        SessionState,
        u64,
        serde_json::Value,
        serde_json::Value,
        Option<&'static str>,
    )>,
    /// Since when the session waits on the operator at a turn end.
    turn_end_wait_since: Option<u64>,
    /// Whether the turn-end park was emitted and still holds.
    parked: bool,
}

impl StatePublisher {
    pub fn new(source: StateSource) -> Self {
        Self {
            source,
            last: None,
            turn_end_wait_since: None,
            parked: false,
        }
    }

    /// Observe the tracker at `now_ms` (the runner's clock).
    pub fn observe(&mut self, tracker: &ActivityTracker, now_ms: u64) -> StateUpdate {
        let record = tracker.record();
        let state = session_state(tracker);
        let question = state == SessionState::WaitingOnOperator && question_open(record);
        let login_expired =
            state == SessionState::WaitingOnOperator && !question && tracker.login_expired();
        let reason = login_expired.then_some(LOGIN_EXPIRED_REASON);
        let mut counts = serde_json::Map::new();
        let mut unobservable = Vec::new();
        for (name, class) in classes(record) {
            match class {
                crate::record::Observed::Known(items) => {
                    counts.insert(name.to_owned(), items.len().into());
                }
                crate::record::Observed::Unobservable => unobservable.push(name),
            }
        }
        let counts = serde_json::Value::Object(counts);
        let unobservable = serde_json::Value::from(unobservable);

        let mut update = StateUpdate::default();
        let changed = self.last.as_ref().is_none_or(
            |(last, _, last_counts, last_unobservable, last_reason)| {
                *last != state
                    || *last_counts != counts
                    || *last_unobservable != unobservable
                    || *last_reason != reason
            },
        );
        if changed {
            let since = match &self.last {
                Some((last, since, _, _, _)) if *last == state => *since,
                _ => now_ms,
            };
            let source = if question {
                NATIVE_QUESTION_SOURCE
            } else {
                self.source.as_str()
            };
            let mut payload = serde_json::json!({
                "state": state.as_str(),
                "source": source,
                "since": since,
                "counts": counts,
                "unobservable": unobservable,
                "next_deadline": tracker.next_deadline(),
            });
            if let Some(reason) = reason {
                payload["reason"] = reason.into();
            }
            update.payload = Some(payload);
            self.last = Some((state, since, counts, unobservable, reason));
        }

        // An expired login cannot resolve by itself, so it parks at once, as
        // a question does (§ Where the state is computed and how it travels).
        if login_expired {
            self.turn_end_wait_since = None;
            if !self.parked {
                self.parked = true;
                update.park = true;
                update.park_kind = Some(ParkKind::LoginExpired);
            }
            return update;
        }

        // The turn-end wait: a question parks itself through the question
        // pipe, at once, so only a turn end waits for the quiet period here.
        if state == SessionState::WaitingOnOperator && !question && record.turn == Turn::Ended {
            let since = *self.turn_end_wait_since.get_or_insert(now_ms);
            if !self.parked && now_ms.saturating_sub(since) >= crate::QUIET_PERIOD_MS {
                self.parked = true;
                update.park = true;
                update.park_kind = Some(ParkKind::TurnEnded);
            }
        } else {
            self.turn_end_wait_since = None;
            if self.parked && state != SessionState::WaitingOnOperator {
                self.parked = false;
                update.resume = true;
            }
        }
        update
    }

    /// When the published state can next change without a new signal: the
    /// end of a turn end's quiet period, or the tracker's next deadline.
    pub fn next_wakeup(&self, tracker: &ActivityTracker) -> Option<u64> {
        let park = self
            .turn_end_wait_since
            .filter(|_| !self.parked)
            .map(|since| since + crate::QUIET_PERIOD_MS);
        [park, tracker.next_deadline()].into_iter().flatten().min()
    }
}

/// Whether the screen shows something only the operator can answer.
fn question_open(record: &ActivityRecord) -> bool {
    matches!(
        record.ui,
        Ui::Question | Ui::Permission | Ui::Menu(_) | Ui::Dialog(_)
    )
}
