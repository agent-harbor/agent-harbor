// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 live signals (Live-Upgrades.md § Generic signals): each signal the
//! runner observes moves the activity record, and the checkpoint predicate reads
//! the record. A disagreement between a generic signal and the agent's report is
//! logged as a discrepancy and treated as running.

use ah_agent_activity::{
    ActivityTracker, Blocker, Draft, Observability, ParkKind, Signal, Ui, checkpoint_blockers,
    is_safe_checkpoint,
};

fn started_turn() -> ActivityTracker {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    tracker
}

#[test]
fn a_new_session_is_not_a_checkpoint_until_it_is_observed() {
    let tracker = ActivityTracker::new(Observability::all());
    assert!(!is_safe_checkpoint(tracker.record()));
    assert!(!checkpoint_blockers(tracker.record()).is_empty());
}

#[test]
fn a_tool_call_blocks_until_its_result_arrives() {
    let mut tracker = started_turn();
    tracker.apply(Signal::ToolStarted {
        id: "toolu_1".into(),
        command: "cargo test".into(),
    });
    // The turn is still running inside the tool call.
    assert_eq!(
        checkpoint_blockers(tracker.record()),
        vec![Blocker::TurnRunning, Blocker::ToolExecution]
    );

    tracker.apply(Signal::ToolFinished {
        id: "toolu_1".into(),
    });
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    assert!(is_safe_checkpoint(tracker.record()));
}

#[test]
fn a_sub_agent_blocks_until_it_stops() {
    let mut tracker = started_turn();
    tracker.apply(Signal::SubAgentStarted {
        id: "task-1".into(),
    });
    assert_eq!(
        checkpoint_blockers(tracker.record()),
        vec![Blocker::TurnRunning, Blocker::SubAgent]
    );
    tracker.apply(Signal::SubAgentFinished {
        id: "task-1".into(),
    });
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    assert!(is_safe_checkpoint(tracker.record()));
}

#[test]
fn the_turn_end_hook_ends_the_turn_and_the_kind_decides_it() {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    assert!(is_safe_checkpoint(tracker.record()));
}

/// A park whose kind is unknown is not a turn end: the checkpoint never reads
/// a label as a turn end.
#[test]
fn an_unknown_park_does_not_end_the_turn() {
    let mut tracker = started_turn();
    tracker.apply(Signal::Parked(ParkKind::Unknown));
    assert!(!is_safe_checkpoint(tracker.record()));
}

#[test]
fn a_question_pending_blocks_the_checkpoint() {
    let mut tracker = started_turn();
    tracker.apply(Signal::Parked(ParkKind::QuestionPending));
    assert_eq!(
        checkpoint_blockers(tracker.record()),
        vec![Blocker::TurnRunning, Blocker::Question]
    );
}

#[test]
fn background_work_and_watchers_are_recorded_and_do_not_block() {
    let mut tracker = started_turn();
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    tracker.apply(Signal::BackgroundStarted {
        pid: 3_349_414,
        command: "just test-rust-package-focused ah-cli".into(),
        cwd: Some("~/work".into()),
    });
    tracker.apply(Signal::WatcherStarted {
        id: "mon-1".into(),
        kind: "Monitor".into(),
        command: "until grep -q RC= out; do sleep 5; done".into(),
    });
    assert!(is_safe_checkpoint(tracker.record()));
    assert_eq!(tracker.record().background.items().len(), 1);
    assert_eq!(tracker.record().watchers.items().len(), 1);
}

/// The verified case of LU-M5: Claude Code reports a backgrounded task as ended
/// while its relay keeper still runs. The discrepancy is logged, and the
/// keeper is treated as running.
#[test]
fn discrepancy_is_logged() {
    let mut tracker = started_turn();
    tracker.apply(Signal::BackgroundStarted {
        pid: 3_349_414,
        command: "cargo build".into(),
        cwd: None,
    });
    tracker.apply(Signal::BackgroundReportedEnded { pid: 3_349_414 });

    let discrepancies = tracker.discrepancies();
    assert_eq!(discrepancies.len(), 1);
    assert_eq!(discrepancies[0].field, "background");
    assert_eq!(
        tracker.record().background.items().len(),
        1,
        "treated as running"
    );
}

#[test]
fn agreement_logs_no_discrepancy() {
    let mut tracker = started_turn();
    tracker.apply(Signal::BackgroundStarted {
        pid: 7,
        command: "x".into(),
        cwd: None,
    });
    tracker.apply(Signal::BackgroundEnded { pid: 7 });
    tracker.apply(Signal::BackgroundReportedEnded { pid: 7 });
    assert!(tracker.discrepancies().is_empty());
}

#[test]
fn queued_input_is_recorded_until_it_is_taken() {
    let mut tracker = started_turn();
    tracker.apply(Signal::QueuedInput {
        text: "next prompt".into(),
    });
    assert_eq!(tracker.record().queued_input.items().len(), 1);
    tracker.apply(Signal::QueuedInputTaken {
        text: "next prompt".into(),
    });
    assert!(tracker.record().queued_input.items().is_empty());
}

/// A class the agent does not let the runner observe blocks the checkpoint, and
/// it is never read as empty (OD-19 (c)).
#[test]
fn an_unobservable_class_blocks_the_checkpoint() {
    let observable = Observability {
        sub_agents: false,
        ..Observability::all()
    };
    let mut tracker = ActivityTracker::new(observable);
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    assert_eq!(
        checkpoint_blockers(tracker.record()),
        vec![Blocker::Unobservable("sub_agents")]
    );
}

/// The draft the screen shows reaches the record, where the runner's
/// checkpoint reads it to keep it for the resume (LU-M6). The record never
/// serializes it (OD-4).
#[test]
fn the_draft_signal_sets_the_records_draft() {
    let mut tracker = ActivityTracker::new(Observability::all());
    assert_eq!(tracker.record().draft, Draft::Empty);
    tracker.apply(Signal::Draft(Draft::Text("half a sentence".into())));
    assert_eq!(
        tracker.record().draft,
        Draft::Text("half a sentence".into())
    );
    tracker.apply(Signal::Draft(Draft::Unreadable));
    assert_eq!(tracker.record().draft, Draft::Unreadable);
    let json = serde_json::to_string(tracker.record()).expect("record serializes");
    assert!(
        !json.contains("sentence"),
        "the draft is never serialized: {json}"
    );
}
