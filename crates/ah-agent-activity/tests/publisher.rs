// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M3: what the recorder publishes for a session's state
//! (`specs/Session-Activity-States.md` § Where the state is computed and how
//! it travels): one `session.activity.state` payload per change, and the
//! park only after `waiting_on_operator` has held for the quiet period.
//!
//! No mocks: a real `ActivityTracker` fed the signals the recorder applies.

use ah_agent_activity::{
    ActivityTracker, ClaudeTaskLedger, Observability, ParkKind, QUIET_PERIOD_MS, Signal,
    StatePublisher, StateSource, Ui,
};

const T0: u64 = 1_793_836_800_000;

fn claude_tracker() -> ActivityTracker {
    ActivityTracker::new(ClaudeTaskLedger::observability())
}

fn stop(tracker: &mut ActivityTracker, at_ms: u64) {
    tracker.apply(Signal::Tick { now_ms: at_ms });
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms,
    });
}

#[test]
fn test_ni_m3_a_plain_turn_end_parks_after_the_quiet_period() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    let first = publisher.observe(&tracker, T0);
    assert_eq!(first.payload.as_ref().unwrap()["state"], "idle");
    assert!(!first.park);

    tracker.apply(Signal::TurnStarted);
    let working = publisher.observe(&tracker, T0 + 1_000);
    assert_eq!(working.payload.as_ref().unwrap()["state"], "working");
    assert_eq!(working.payload.as_ref().unwrap()["since"], T0 + 1_000);

    stop(&mut tracker, T0 + 2_000);
    let stopped = publisher.observe(&tracker, T0 + 2_000);
    let payload = stopped.payload.expect("the state changed");
    assert_eq!(payload["state"], "waiting_on_operator");
    assert_eq!(payload["source"], "claude-task-ledger");
    assert!(!stopped.park, "the park waits for the quiet period");
    assert_eq!(
        publisher.next_wakeup(&tracker),
        Some(T0 + 2_000 + QUIET_PERIOD_MS)
    );

    // Nothing changed: no payload, and still no park.
    let early = publisher.observe(&tracker, T0 + 2_000 + QUIET_PERIOD_MS - 1);
    assert!(early.payload.is_none());
    assert!(!early.park);

    let due = publisher.observe(&tracker, T0 + 2_000 + QUIET_PERIOD_MS);
    assert!(due.park, "waiting_on_operator held for the quiet period");
    assert!(due.payload.is_none());
    // The park is emitted once.
    assert!(!publisher.observe(&tracker, T0 + 60_000).park);
}

#[test]
fn test_ni_m3_a_turn_that_continues_within_the_quiet_period_is_never_parked() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    stop(&mut tracker, T0);
    publisher.observe(&tracker, T0);
    // A Stop hook's feedback continues the turn two seconds later.
    tracker.apply(Signal::TurnEvidence { at_ms: T0 + 2_000 });
    let resumed = publisher.observe(&tracker, T0 + 2_000);
    assert_eq!(resumed.payload.unwrap()["state"], "working");
    assert!(!resumed.resume, "nothing was parked, so nothing is resumed");
    assert!(!publisher.observe(&tracker, T0 + 10_000).park);
}

#[test]
fn test_ni_m3_self_resuming_work_is_published_and_not_parked() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::SubAgentStarted { id: "a1".into() });
    publisher.observe(&tracker, T0);
    stop(&mut tracker, T0 + 1_000);
    let waiting = publisher.observe(&tracker, T0 + 1_000);
    let payload = waiting.payload.unwrap();
    assert_eq!(payload["state"], "waiting_on_background");
    assert_eq!(payload["counts"]["sub_agents"], 1);
    assert_eq!(payload["counts"]["queued_input"], 0);
    assert!(!publisher.observe(&tracker, T0 + 60_000).park);

    // The sub-agent ends while the turn is ended: the session now waits on
    // the operator, and parks once that has held for the quiet period.
    tracker.apply(Signal::TaskEnded { id: "a1".into() });
    let ended = publisher.observe(&tracker, T0 + 61_000);
    assert_eq!(ended.payload.unwrap()["state"], "waiting_on_operator");
    assert!(!ended.park);
    assert!(publisher.observe(&tracker, T0 + 61_000 + QUIET_PERIOD_MS).park);
}

#[test]
fn test_ni_m3_a_parked_session_that_leaves_waiting_on_operator_is_resumed() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    stop(&mut tracker, T0);
    publisher.observe(&tracker, T0);
    assert!(publisher.observe(&tracker, T0 + QUIET_PERIOD_MS).park);
    // A peer message starts a turn without a UserPromptSubmit.
    tracker.apply(Signal::TurnEvidence { at_ms: T0 + 9_000 });
    let update = publisher.observe(&tracker, T0 + 9_000);
    assert!(update.resume);
    assert_eq!(update.payload.unwrap()["state"], "working");
    assert!(!publisher.observe(&tracker, T0 + 9_001).resume);
}

#[test]
fn test_ni_m3_a_count_change_in_the_same_state_keeps_its_since() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    publisher.observe(&tracker, T0);
    tracker.apply(Signal::SubAgentStarted { id: "a1".into() });
    let update = publisher.observe(&tracker, T0 + 3_000);
    let payload = update.payload.expect("the counts changed");
    assert_eq!(payload["state"], "working");
    assert_eq!(payload["since"], T0);
    assert_eq!(payload["counts"]["sub_agents"], 1);
}

#[test]
fn test_ni_m3_a_question_is_attributed_to_the_question_and_not_parked_as_a_turn_end() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Screen(Ui::Question));
    let update = publisher.observe(&tracker, T0);
    let payload = update.payload.unwrap();
    assert_eq!(payload["state"], "waiting_on_operator");
    assert_eq!(payload["source"], "native-question");
    // The question pipe parks a question itself, at once.
    assert!(!publisher.observe(&tracker, T0 + 60_000).park);
}

#[test]
fn test_ni_m3_unobservable_classes_are_listed_and_not_counted() {
    let tracker = ActivityTracker::new(Observability::none());
    let mut publisher = StatePublisher::new(StateSource::TurnEndHook);
    let payload = publisher.observe(&tracker, T0).payload.unwrap();
    assert_eq!(payload["source"], "turn-end-hook");
    let unobservable: Vec<&str> = payload["unobservable"]
        .as_array()
        .unwrap()
        .iter()
        .map(|class| class.as_str().unwrap())
        .collect();
    assert!(unobservable.contains(&"sub_agents"), "{unobservable:?}");
    assert!(payload["counts"].get("sub_agents").is_none());
}

#[test]
fn test_ni_m3_the_exit_is_published_as_ended() {
    let mut tracker = claude_tracker();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    tracker.apply(Signal::TurnStarted);
    stop(&mut tracker, T0);
    publisher.observe(&tracker, T0);
    assert!(publisher.observe(&tracker, T0 + QUIET_PERIOD_MS).park);
    tracker.apply(Signal::AgentExited);
    let update = publisher.observe(&tracker, T0 + 20_000);
    assert_eq!(update.payload.unwrap()["state"], "ended");
}

/// An open question outlives its agent (operator decision, 2026-11-10;
/// `specs/Session-Activity-States.md` § A question outlives its agent): the
/// agent exits with a question on screen, and the state published at the
/// exit is `waiting_on_operator` from the question, not `ended`. A turn end
/// does not outlive the agent (the test above).
#[test]
fn test_ni_m3_an_open_question_outlives_the_agents_exit() {
    for ui in [Ui::Question, Ui::Permission] {
        let mut tracker = claude_tracker();
        let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
        tracker.apply(Signal::TurnStarted);
        tracker.apply(Signal::Screen(ui.clone()));
        publisher.observe(&tracker, T0);
        tracker.apply(Signal::AgentExited);
        assert_eq!(
            ah_agent_activity::session_state(&tracker),
            ah_agent_activity::SessionState::WaitingOnOperator,
            "{ui:?}"
        );
        let update = publisher.observe(&tracker, T0 + 20_000);
        assert_eq!(update.payload, None, "{ui:?}: the state did not change");
        assert!(!update.resume, "{ui:?}: nothing answered the question");
    }
}
