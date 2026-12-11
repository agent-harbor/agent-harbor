// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 live signals (Live-Upgrades.md § Generic signals): each signal the
//! runner observes moves the activity record, and the checkpoint predicate reads
//! the record. A disagreement between a generic signal and the agent's report is
//! logged as a discrepancy and treated as running.

use ah_agent_activity::{
    ActivityTracker, Blocker, Draft, Observability, ParkKind, Signal, Turn, Ui,
    checkpoint_blockers, is_safe_checkpoint,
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

/// Evidence starts a turn only when it is newer than the last turn end
/// (`specs/Session-Activity-States.md` § Turn starts): a line stamped with the
/// turn end's own millisecond is not newer, so it leaves the turn ended, and
/// the first later line starts the next turn.
#[test]
fn evidence_stamped_at_the_turn_end_does_not_restart_the_turn() {
    let mut tracker = started_turn();
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 5_000,
    });
    tracker.apply(Signal::TurnEvidence { at_ms: 5_000 });
    assert_eq!(tracker.record().turn, Turn::Ended);
    assert!(is_safe_checkpoint(tracker.record()));

    tracker.apply(Signal::TurnEvidence { at_ms: 5_001 });
    assert_eq!(tracker.record().turn, Turn::Running);
}

/// While a question is drawn over the screen, the tracker keeps the screen it
/// was drawn over: the one the screen shows again once the question closes
/// (OD-19 (a)). A second report of the same question keeps that screen, not
/// the question itself, and with no question on the screen there is none.
#[test]
fn a_question_keeps_the_screen_it_was_drawn_over() {
    let mut tracker = started_turn();
    assert_eq!(tracker.ui_before_question(), None, "no question yet");

    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::QuestionPending,
        at_ms: 1_000,
    });
    assert_eq!(tracker.record().ui, Ui::Question);
    assert_eq!(tracker.ui_before_question(), Some(&Ui::IdlePrompt));

    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::QuestionPending,
        at_ms: 1_001,
    });
    assert_eq!(tracker.ui_before_question(), Some(&Ui::IdlePrompt));

    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    assert_eq!(tracker.ui_before_question(), None, "the question closed");
}

/// The runner writes each discrepancy once: taking them returns those logged
/// since the last take and forgets them (LU-M5).
#[test]
fn a_discrepancy_is_taken_once() {
    let mut tracker = started_turn();
    tracker.apply(Signal::BackgroundStarted {
        pid: 3_349_414,
        command: "cargo build".into(),
        cwd: None,
    });
    tracker.apply(Signal::BackgroundReportedEnded { pid: 3_349_414 });

    let taken = tracker.take_discrepancies();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].field, "background");
    assert!(tracker.discrepancies().is_empty(), "forgotten once taken");
    assert!(tracker.take_discrepancies().is_empty(), "not taken twice");
}

/// Each item is recorded as the restart capture lists it (Live-Upgrades.md
/// § The restart capture (LU-AREQ9)), so the resume summary can name what was
/// running: where it was observed, and what it runs. A backgrounded shell is
/// its relay keeper's process, a watcher is the agent's own child under the
/// agent's name for it, and background work the agent reports is its report.
#[test]
fn each_item_names_its_source_and_what_it_runs() {
    type Named<'a> = (
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        Option<u32>,
        Option<&'a str>,
    );
    fn named(item: &ah_agent_activity::ActivityItem) -> Named<'_> {
        (
            item.source.as_str(),
            item.command.as_deref(),
            item.agent_kind.as_deref(),
            item.pid,
            item.cwd.as_deref(),
        )
    }

    let mut tracker = started_turn();
    tracker.apply(Signal::ToolStarted {
        id: "toolu_1".into(),
        command: "cargo test".into(),
    });
    tracker.apply(Signal::BackgroundStarted {
        pid: 3_349_414,
        command: "just test-rust-package-focused ah-cli".into(),
        cwd: Some("~/work".into()),
    });
    tracker.apply(Signal::BackgroundTaskStarted {
        id: "b1".into(),
        command: "npm run dev".into(),
        now_ms: 1_000,
    });
    tracker.apply(Signal::WatcherStarted {
        id: "bv45hgcl7".into(),
        kind: "Monitor".into(),
        command: "until grep -q RC= out; do sleep 5; done".into(),
    });

    let record = tracker.record();
    assert_eq!(
        named(&record.tool_executions.items()[0]),
        ("relay", Some("cargo test"), None, None, None)
    );
    let background = record.background.items();
    assert_eq!(background.len(), 2);
    assert_eq!(
        named(&background[0]),
        (
            "relay-keeper",
            Some("just test-rust-package-focused ah-cli"),
            None,
            Some(3_349_414),
            Some("~/work"),
        )
    );
    assert_eq!(
        named(&background[1]),
        ("agent-report", Some("npm run dev"), None, None, None)
    );
    assert_eq!(
        named(&record.watchers.items()[0]),
        (
            "agent-child",
            Some("until grep -q RC= out; do sleep 5; done"),
            Some("Monitor"),
            None,
            None,
        )
    );
}
