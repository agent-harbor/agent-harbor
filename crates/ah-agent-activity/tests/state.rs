// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M2: "needs input" and the safe checkpoint are two predicates over one
//! activity record (specs/Session-Activity-States.md § States).

use ah_agent_activity::{
    ActivityTracker, Observability, ParkKind, SessionState, Signal, Ui, is_safe_checkpoint,
    session_state,
};

fn stopped(observable: Observability, before_stop: &[Signal]) -> ActivityTracker {
    let mut tracker = ActivityTracker::new(observable);
    tracker.apply(Signal::TurnStarted);
    for signal in before_stop {
        tracker.apply(signal.clone());
    }
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    tracker
}

#[test]
fn test_ni_m2_checkpoint_and_needs_input_share_one_record() {
    // A Monitor alone: a checkpoint (LU-AREQ8), but not a wait on the operator.
    let monitor = stopped(
        Observability::all(),
        &[Signal::WatcherStarted {
            id: "m1".into(),
            kind: "Monitor".into(),
            command: "tail -f log".into(),
        }],
    );
    assert!(is_safe_checkpoint(monitor.record()));
    assert_eq!(session_state(&monitor), SessionState::WaitingOnBackground);

    // A sub-agent blocks both.
    let sub_agent = stopped(
        Observability::all(),
        &[Signal::SubAgentStarted { id: "a1".into() }],
    );
    assert!(!is_safe_checkpoint(sub_agent.record()));
    assert_eq!(session_state(&sub_agent), SessionState::WaitingOnBackground);

    // A sub-agent class no signal observes blocks the checkpoint (OD-19 (c))
    // and reads as empty for the inbox.
    let unobservable = stopped(
        Observability {
            sub_agents: false,
            ..Observability::all()
        },
        &[],
    );
    assert!(!is_safe_checkpoint(unobservable.record()));
    assert_eq!(
        session_state(&unobservable),
        SessionState::WaitingOnOperator
    );

    // A question needs input while a sub-agent runs, and is no checkpoint.
    let mut question = ActivityTracker::new(Observability::all());
    question.apply(Signal::TurnStarted);
    question.apply(Signal::SubAgentStarted { id: "a1".into() });
    question.apply(Signal::Parked(ParkKind::QuestionPending));
    assert_eq!(session_state(&question), SessionState::WaitingOnOperator);
    assert!(!is_safe_checkpoint(question.record()));
}

#[test]
fn a_session_with_no_turn_is_idle_and_an_exited_one_ended() {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    assert_eq!(session_state(&tracker), SessionState::Idle);
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::SubAgentStarted { id: "a1".into() });
    tracker.apply(Signal::AgentExited);
    assert_eq!(session_state(&tracker), SessionState::Ended);
    assert!(tracker.record().sub_agents.items().is_empty());
}

/// T3 and T7 end watchers and schedules at their deadlines. Unobserved
/// background work has no deadline (T8; NI-OD3, decided 2026-12-11: no
/// bound): it stays until it is seen to end or the agent exits.
#[test]
fn deadlines_end_watchers_and_schedules_but_not_unobserved_background_work() {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::WatcherStarted {
        id: "m1".into(),
        kind: "Monitor".into(),
        command: "watch".into(),
    });
    tracker.apply(Signal::WatcherDeadline {
        id: "m1".into(),
        deadline_ms: Some(1_000),
    });
    tracker.apply(Signal::ScheduleAdded {
        id: "w1".into(),
        kind: "wakeup".into(),
        at_ms: 2_000,
    });
    tracker.apply(Signal::BackgroundTaskStarted {
        id: "b1".into(),
        command: "serve".into(),
        now_ms: 0,
    });
    assert_eq!(tracker.next_deadline(), Some(1_000));
    tracker.apply(Signal::Tick { now_ms: 1_500 });
    assert!(tracker.record().watchers.items().is_empty());
    assert_eq!(tracker.record().schedules.items().len(), 1);
    tracker.apply(Signal::Tick { now_ms: 2_000 });
    assert!(tracker.record().schedules.items().is_empty());
    // Vacuity guard: the command is in the ledger, and no deadline is left.
    assert_eq!(tracker.record().background.items().len(), 1);
    assert_eq!(tracker.next_deadline(), None);
    tracker.apply(Signal::Tick { now_ms: u64::MAX });
    assert_eq!(tracker.record().background.items().len(), 1);

    // The replay's measurement of the rejected proposal still sets a bound.
    let mut bounded =
        ActivityTracker::new(Observability::all()).with_background_bound(Some(7_200_000));
    bounded.apply(Signal::BackgroundTaskStarted {
        id: "b1".into(),
        command: "serve".into(),
        now_ms: 0,
    });
    bounded.apply(Signal::Tick { now_ms: 7_200_000 });
    assert!(bounded.record().background.items().is_empty());
}

#[test]
fn a_park_at_its_own_time_is_not_undone_by_older_evidence() {
    // The runner's clock last ticked at 1 s; the Stop arrived at 5 s; the
    // turn's final line, written at 3 s, is read after the Stop.
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::Tick { now_ms: 1_000 });
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 5_000,
    });
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    tracker.apply(Signal::TurnEvidence { at_ms: 3_000 });
    assert_eq!(session_state(&tracker), SessionState::WaitingOnOperator);
    tracker.apply(Signal::TurnEvidence { at_ms: 5_001 });
    assert_eq!(session_state(&tracker), SessionState::Working);
}

#[test]
fn a_dequeue_takes_the_newest_item_and_a_stop_bounds_what_stays_queued() {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::Tick { now_ms: 0 });
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::QueuedInput { text: "old".into() });
    tracker.apply(Signal::QueuedInput { text: "new".into() });
    tracker.apply(Signal::QueuedInputTakenNewest);
    let left: Vec<_> = tracker
        .record()
        .queued_input
        .items()
        .iter()
        .map(|item| item.text.clone())
        .collect();
    assert_eq!(left, [Some("old".to_owned())]);
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: 10_000,
    });
    assert_eq!(session_state(&tracker), SessionState::WaitingOnBackground);
    tracker.apply(Signal::Tick {
        now_ms: 10_000 + ah_agent_activity::QUEUED_INPUT_TAKEN_AFTER_STOP_MS,
    });
    assert!(tracker.record().queued_input.items().is_empty());
    assert_eq!(session_state(&tracker), SessionState::WaitingOnOperator);

    // A take never makes an unobservable queue known.
    let mut blind = ActivityTracker::new(Observability {
        queued_input: false,
        ..Observability::all()
    });
    blind.apply(Signal::QueuedInputTaken { text: "x".into() });
    blind.apply(Signal::QueuedInputTakenNewest);
    assert_eq!(
        blind.record().queued_input,
        ah_agent_activity::Observed::Unobservable
    );
}

/// NI-OD5: the two dormant states the REST server projects from a session's
/// status travel under their own names, need no input, and round-trip
/// through the published payload's serde form, so a reader that parses the
/// view's `state` back reads the same state. The recorder never computes
/// them: `session_state` has no record from which a status could be read.
#[test]
fn test_ni_od5_stopped_and_interrupted_are_named_states_that_need_no_input() {
    for (state, wire) in [
        (SessionState::Stopped, "stopped"),
        (SessionState::Interrupted, "interrupted"),
    ] {
        assert_eq!(state.as_str(), wire);
        assert!(!state.needs_input(), "{wire} needs no input by itself");
        assert_eq!(
            serde_json::to_value(state).expect("serialize"),
            serde_json::json!(wire)
        );
        assert_eq!(
            serde_json::from_value::<SessionState>(serde_json::json!(wire)).expect("parse"),
            state
        );
    }
}
