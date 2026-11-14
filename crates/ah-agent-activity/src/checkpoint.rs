// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The safe-checkpoint predicate (Live-Upgrades.md § Safe checkpoint, LU-AREQ8):
//!
//! ```text
//! checkpoint  ⇔  turn = ended  ∧  sub_agents = ∅  ∧  tool_executions = ∅
//! ```
//!
//! plus the three readings of OD-19: a question or permission prompt counts as
//! a pending tool execution, a menu over the idle prompt as a turn that has not
//! ended, and an unobservable field as not empty. Watchers, background work and
//! schedules never block a checkpoint.

use crate::record::{ActivityRecord, Observed, Turn, Ui};

/// How long the checkpoint condition must hold before an upgrade acts on it
/// (OD-19 (a)).
pub const QUIET_PERIOD_MS: u64 = 5_000;

/// Why a record is not a safe checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// The turn is still running.
    TurnRunning,
    /// A tool call is running and the agent is waiting on it.
    ToolExecution,
    /// A sub-agent or parallel stream is running.
    SubAgent,
    /// A menu is open over the idle prompt.
    Menu,
    /// Another dialog is open.
    Dialog,
    /// A question or permission prompt awaits an answer (a pending tool
    /// execution, OD-19 (a)).
    Question,
    /// The named field no signal can observe for this agent and version
    /// (OD-19 (c)).
    Unobservable(&'static str),
}

impl Blocker {
    /// The blocker's name on the wire (`session.activity.checkpoint`): stable,
    /// lower snake case, and `unobservable:<field>` for OD-19 (c).
    pub fn label(&self) -> String {
        match self {
            Blocker::TurnRunning => "turn_running".to_owned(),
            Blocker::ToolExecution => "tool_execution".to_owned(),
            Blocker::SubAgent => "sub_agent".to_owned(),
            Blocker::Menu => "menu".to_owned(),
            Blocker::Dialog => "dialog".to_owned(),
            Blocker::Question => "question".to_owned(),
            Blocker::Unobservable(field) => format!("unobservable:{field}"),
        }
    }
}

/// Every reason `record` is not a safe checkpoint, in a fixed order. Empty when
/// it is one.
pub fn checkpoint_blockers(record: &ActivityRecord) -> Vec<Blocker> {
    let mut blockers = Vec::new();
    match record.turn {
        Turn::Ended => {}
        Turn::Running => blockers.push(Blocker::TurnRunning),
        Turn::Unobservable => blockers.push(Blocker::Unobservable("turn")),
    }
    push_if_nonempty(
        &record.tool_executions,
        "tool_executions",
        Blocker::ToolExecution,
        &mut blockers,
    );
    push_if_nonempty(
        &record.sub_agents,
        "sub_agents",
        Blocker::SubAgent,
        &mut blockers,
    );
    // A dialog over the prompt (trust, bypass-permissions) is read like a menu:
    // the turn has not returned to its prompt. OD-19 (a) errs toward waiting.
    match &record.ui {
        Ui::IdlePrompt => {}
        Ui::Menu(_) => blockers.push(Blocker::Menu),
        Ui::Dialog(_) => blockers.push(Blocker::Dialog),
        Ui::Question | Ui::Permission => blockers.push(Blocker::Question),
        Ui::Unknown => blockers.push(Blocker::Unobservable("ui")),
    }
    blockers
}

/// Whether `record` is a safe checkpoint (before the quiet period).
pub fn is_safe_checkpoint(record: &ActivityRecord) -> bool {
    checkpoint_blockers(record).is_empty()
}

/// Whether a resumed agent is confirmed (`specs/Live-Upgrades.md` § Stop and
/// resume, step 6): it is back at its idle prompt with nothing running.
///
/// This is the checkpoint's predicate read for a process that has had no turn
/// yet: an agent resumed from its transcript has seen no turn end, so a `turn`
/// that cannot be observed does not count against it. Everything else the
/// checkpoint reads still does: a running tool or sub-agent, a menu, dialog or
/// question, a screen that is not the idle prompt, and a turn that is running.
///
/// An agent whose `resume_behavior` says it starts a turn by itself after the
/// stop (`starts_turn_itself`) is confirmed by that turn running instead.
pub fn is_resume_confirmed(record: &ActivityRecord, starts_turn_itself: bool) -> bool {
    if starts_turn_itself {
        return record.turn == Turn::Running;
    }
    checkpoint_blockers(record)
        .into_iter()
        .all(|blocker| blocker == Blocker::Unobservable("turn"))
}

/// Adds `blocker` when the class holds items or cannot be observed. A class
/// that is known to be empty adds nothing.
fn push_if_nonempty(
    field: &Observed,
    name: &'static str,
    blocker: Blocker,
    out: &mut Vec<Blocker>,
) {
    match field {
        Observed::Known(items) if items.is_empty() => {}
        Observed::Known(_) => out.push(blocker),
        Observed::Unobservable => out.push(Blocker::Unobservable(name)),
    }
}

/// Tracks how long the checkpoint condition has held (OD-19 (a)). The caller
/// feeds it each observation with a monotonic clock in milliseconds.
#[derive(Clone, Debug, Default)]
pub struct QuietPeriod {
    since: Option<u64>,
}

impl QuietPeriod {
    /// Records one observation. Returns `true` once the condition has held
    /// continuously for [`QUIET_PERIOD_MS`]. A `false` observation restarts the
    /// period, so a keystroke or a new tool call resets it.
    pub fn observe(&mut self, now_ms: u64, condition_holds: bool) -> bool {
        if !condition_holds {
            self.since = None;
            return false;
        }
        // A clock that moved backwards restarts the period from now; otherwise
        // the period would never complete until the clock passed its old start.
        let since = match self.since {
            Some(since) if now_ms >= since => since,
            _ => {
                self.since = Some(now_ms);
                now_ms
            }
        };
        now_ms - since >= QUIET_PERIOD_MS
    }
}
