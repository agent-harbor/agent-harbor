// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 checkpoint rules (Live-Upgrades.md § Safe checkpoint, LU-AREQ8,
//! OD-15, OD-19): a safe checkpoint is the end of a turn with no sub-agents
//! and no pending tool executions; watchers, background work and schedules
//! never block it; a menu or question counts as the pending state it is; a
//! field nothing can observe counts as not empty.

use ah_agent_activity::{
    ActivityItem, ActivityRecord, Blocker, Observed, QUIET_PERIOD_MS, QuietPeriod, Turn, Ui,
    checkpoint_blockers, is_resume_confirmed, is_safe_checkpoint,
};

fn item(source: &str) -> ActivityItem {
    ActivityItem {
        source: source.into(),
        ..Default::default()
    }
}

#[test]
fn checkpoint_waits_for_running_tool() {
    let mut record = ActivityRecord::idle();
    record.tool_executions = Observed::Known(vec![ActivityItem {
        command: Some("cargo test".into()),
        ..item("relay")
    }]);
    assert!(!is_safe_checkpoint(&record));
    assert_eq!(checkpoint_blockers(&record), vec![Blocker::ToolExecution]);
}

#[test]
fn checkpoint_waits_for_open_menu() {
    let mut record = ActivityRecord::idle();
    record.ui = Ui::Menu("rate-limit".into());
    assert!(!is_safe_checkpoint(&record));
    assert_eq!(checkpoint_blockers(&record), vec![Blocker::Menu]);
}

#[test]
fn checkpoint_waits_for_sub_agent() {
    let mut record = ActivityRecord::idle();
    record.sub_agents = Observed::Known(vec![item("task")]);
    assert!(!is_safe_checkpoint(&record));
    assert_eq!(checkpoint_blockers(&record), vec![Blocker::SubAgent]);

    // The sub-agent's SubagentStop empties the list: the checkpoint holds.
    record.sub_agents = Observed::Known(vec![]);
    assert!(is_safe_checkpoint(&record));
}

#[test]
fn checkpoint_not_blocked_by_watcher() {
    let mut record = ActivityRecord::idle();
    record.watchers = Observed::Known(vec![item("agent-child")]);
    record.background = Observed::Known(vec![item("relay-keeper")]);
    record.schedules = Observed::Known(vec![item("agent-report")]);
    assert!(is_safe_checkpoint(&record));
    assert!(checkpoint_blockers(&record).is_empty());
}

#[test]
fn running_turn_blocks_checkpoint() {
    let mut record = ActivityRecord::idle();
    record.turn = Turn::Running;
    assert_eq!(checkpoint_blockers(&record), vec![Blocker::TurnRunning]);
}

/// OD-19 (a): a question or permission prompt is a pending tool execution.
#[test]
fn pending_question_counts_as_pending_tool() {
    let mut record = ActivityRecord::idle();
    record.ui = Ui::Question;
    assert_eq!(checkpoint_blockers(&record), vec![Blocker::Question]);
    record.ui = Ui::Permission;
    assert_eq!(checkpoint_blockers(&record), vec![Blocker::Question]);
}

/// OD-19 (c): a field no signal can observe counts as not empty.
#[test]
fn unobservable_sub_agents_count_as_not_empty() {
    let mut record = ActivityRecord::idle();
    record.sub_agents = Observed::Unobservable;
    assert!(!is_safe_checkpoint(&record));
    assert_eq!(
        checkpoint_blockers(&record),
        vec![Blocker::Unobservable("sub_agents")]
    );
}

/// OD-19 (c) for the UI: an unreadable screen is not an idle prompt.
#[test]
fn unknown_screen_blocks_checkpoint() {
    let mut record = ActivityRecord::idle();
    record.ui = Ui::Unknown;
    assert_eq!(
        checkpoint_blockers(&record),
        vec![Blocker::Unobservable("ui")]
    );
}

/// OD-19 (a): the condition must hold for a 5 s quiet period before an
/// upgrade acts on it. A break in the condition restarts the period.
#[test]
fn checkpoint_must_hold_for_the_quiet_period() {
    assert_eq!(QUIET_PERIOD_MS, 5_000);
    let mut quiet = QuietPeriod::default();
    assert!(!quiet.observe(0, true));
    assert!(!quiet.observe(4_999, true));
    assert!(quiet.observe(5_000, true));
    assert!(!quiet.observe(5_100, false), "a break ends the period");
    assert!(!quiet.observe(5_200, true), "a new period starts at 5 200");
    assert!(quiet.observe(10_200, true));
}

/// A clock that moves backwards restarts the period from the new reading, so
/// the period still completes instead of waiting for the old start to pass.
#[test]
fn quiet_period_recovers_from_clock_regression() {
    let mut quiet = QuietPeriod::default();
    assert!(!quiet.observe(100_000, true));
    assert!(
        !quiet.observe(50_000, true),
        "the clock went back: a new period starts"
    );
    assert!(quiet.observe(55_000, true));
}

/// A resumed agent is confirmed when it is back at its idle prompt with
/// nothing running. It has had no turn since the resume, so a `turn` nothing
/// can observe does not count against it (LU-M6, step 6 of Stop and resume).
#[test]
fn a_resumed_agent_at_its_idle_prompt_is_confirmed_without_a_turn() {
    let mut record = ActivityRecord::idle();
    record.turn = Turn::Unobservable;
    assert!(
        !is_safe_checkpoint(&record),
        "the checkpoint predicate itself still needs the turn"
    );
    assert!(is_resume_confirmed(&record, false));
}

#[test]
fn a_resume_is_not_confirmed_while_anything_else_is_open() {
    let blocked: Vec<(&str, ActivityRecord)> = vec![
        ("running turn", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Running;
            record
        }),
        ("running tool", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Unobservable;
            record.tool_executions = Observed::Known(vec![item("relay")]);
            record
        }),
        ("sub-agent", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Unobservable;
            record.sub_agents = Observed::Known(vec![item("task")]);
            record
        }),
        ("menu", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Unobservable;
            record.ui = Ui::Menu("rate-limit".into());
            record
        }),
        ("dialog", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Unobservable;
            record.ui = Ui::Dialog("trust this folder".into());
            record
        }),
        ("question", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Unobservable;
            record.ui = Ui::Question;
            record
        }),
        ("a screen nobody could read", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Unobservable;
            record.ui = Ui::Unknown;
            record
        }),
        ("tool executions nothing can observe", {
            let mut record = ActivityRecord::idle();
            record.turn = Turn::Unobservable;
            record.tool_executions = Observed::Unobservable;
            record
        }),
    ];
    for (name, record) in blocked {
        assert!(!is_resume_confirmed(&record, false), "{name}");
    }
}

/// An agent that continues an interrupted turn by itself is confirmed by that
/// turn running, not by an idle prompt it will not show.
#[test]
fn an_agent_that_starts_a_turn_itself_is_confirmed_by_the_turn() {
    let mut running = ActivityRecord::idle();
    running.turn = Turn::Running;
    running.ui = Ui::Unknown;
    assert!(is_resume_confirmed(&running, true));

    let idle = ActivityRecord::idle();
    assert!(
        !is_resume_confirmed(&idle, true),
        "an idle prompt is not the turn the agent was to start"
    );
}
