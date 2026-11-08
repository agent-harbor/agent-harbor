// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the checkpoint the daemon can query (Live-Upgrades.md § Safe
//! checkpoint). The runner publishes `session.activity.checkpoint` whenever
//! the blockers of its activity record change, for every agent; the daemon
//! decides whether the checkpoint is *reached* with the 5 s quiet period of
//! OD-19 (a), from when the condition began to hold.
//!
//! No mocks: a real `ActivityTracker` fed the signals the recorder applies.

use ah_agent_activity::{
    ActivityTracker, CHECKPOINT_EVENT, CheckpointPublisher, CheckpointReport, HEARTBEAT_MS,
    Observability, ParkKind, QUIET_PERIOD_MS, STALE_AFTER_MS, Signal, Ui,
};

/// A lost heartbeat is tolerated: the staleness bound is longer than two beats.
const _: () = assert!(HEARTBEAT_MS * 2 < STALE_AFTER_MS);

const T0: u64 = 1_793_836_800_000;

/// An agent whose every class is observed, at its idle prompt after a turn.
fn idle_tracker() -> ActivityTracker {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    tracker
}

fn report(payload: &serde_json::Value) -> CheckpointReport {
    CheckpointReport::from_payload(payload.to_string().as_bytes())
        .expect("the publisher's payload parses")
        .at(T0)
}

#[test]
fn checkpoint_event_name_is_stable() {
    assert_eq!(CHECKPOINT_EVENT, "session.activity.checkpoint");
}

#[test]
fn checkpoint_publisher_reports_each_change_once() {
    let mut tracker = idle_tracker();
    let mut publisher = CheckpointPublisher::new();

    let first = publisher.observe(&tracker, T0).expect("the first observation publishes");
    assert_eq!(first["safe"], true);
    assert_eq!(first["blockers"], serde_json::json!([]));
    assert_eq!(first["holds_since"], T0);
    assert!(
        publisher.observe(&tracker, T0 + 3_000).is_none(),
        "nothing changed, so nothing is published"
    );

    tracker.apply(Signal::ToolStarted {
        id: "t1".into(),
        command: "sleep 30".into(),
    });
    let busy = publisher.observe(&tracker, T0 + 4_000).expect("a tool call changes it");
    assert_eq!(busy["safe"], false);
    assert_eq!(busy["blockers"], serde_json::json!(["tool_execution"]));
    assert_eq!(busy["holds_since"], serde_json::Value::Null);

    tracker.apply(Signal::ToolFinished { id: "t1".into() });
    let again = publisher.observe(&tracker, T0 + 9_000).expect("the tool ended");
    assert_eq!(again["safe"], true);
    assert_eq!(
        again["holds_since"],
        T0 + 9_000,
        "the quiet period restarts when the condition holds again"
    );
}

#[test]
fn checkpoint_names_every_blocker() {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::SubAgentStarted { id: "a".into() });
    tracker.apply(Signal::Screen(Ui::Menu("rate limit".into())));
    let mut publisher = CheckpointPublisher::new();
    let payload = publisher.observe(&tracker, T0).unwrap();
    assert_eq!(
        payload["blockers"],
        serde_json::json!(["turn_running", "sub_agent", "menu"])
    );
}

#[test]
fn checkpoint_unobservable_field_blocks_and_is_named() {
    let mut tracker = ActivityTracker::new(Observability::none());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    let mut publisher = CheckpointPublisher::new();
    let payload = publisher.observe(&tracker, T0).unwrap();
    assert_eq!(payload["safe"], false);
    assert_eq!(
        payload["blockers"],
        serde_json::json!(["unobservable:tool_executions", "unobservable:sub_agents"])
    );
}

#[test]
fn checkpoint_is_reached_only_after_the_quiet_period() {
    let mut tracker = idle_tracker();
    let mut publisher = CheckpointPublisher::new();
    let safe = report(&publisher.observe(&tracker, T0).unwrap());
    assert!(!safe.reached(T0), "the condition has not held yet");
    assert!(!safe.reached(T0 + QUIET_PERIOD_MS - 1));
    assert!(safe.reached(T0 + QUIET_PERIOD_MS));

    tracker.apply(Signal::ToolStarted {
        id: "t".into(),
        command: "make".into(),
    });
    let busy = report(&publisher.observe(&tracker, T0 + 6_000).unwrap());
    assert!(!busy.reached(T0 + 60_000), "a blocker never reaches it");
    assert_eq!(busy.blockers, vec!["tool_execution".to_string()]);
    // A clock that reads earlier than the start (another host) is not reached.
    assert!(!safe.reached(T0 - 1));
}

#[test]
fn checkpoint_report_refuses_what_it_cannot_read() {
    assert!(CheckpointReport::from_payload(b"not json").is_none());
    assert!(CheckpointReport::from_payload(br#"{"blockers":[]}"#).is_none());
    // A report that says safe but names a blocker is not safe.
    let contradictory = br#"{"safe":true,"blockers":["menu"],"holds_since":1}"#;
    assert!(
        !CheckpointReport::from_payload(contradictory)
            .map(|report| report.reached(u64::MAX))
            .unwrap_or(false)
    );
}

#[test]
fn checkpoint_publisher_repeats_an_unchanged_report_as_a_heartbeat() {
    let tracker = idle_tracker();
    let mut publisher = CheckpointPublisher::new();
    publisher.observe(&tracker, T0).unwrap();
    assert!(publisher.observe(&tracker, T0 + HEARTBEAT_MS - 1).is_none());
    let beat = publisher
        .observe(&tracker, T0 + HEARTBEAT_MS)
        .expect("a report goes out once the heartbeat is due");
    assert_eq!(
        beat["holds_since"], T0,
        "a heartbeat does not restart the quiet period"
    );
    assert!(publisher.observe(&tracker, T0 + HEARTBEAT_MS + 1).is_none());
}

/// A report whose runner went silent (it died, was replaced by a recorder that
/// publishes none, or the session was resumed) must not stay "reached".
#[test]
fn checkpoint_report_goes_stale_when_the_runner_goes_silent() {
    let mut tracker = idle_tracker();
    let mut publisher = CheckpointPublisher::new();
    let safe = report(&publisher.observe(&tracker, T0).unwrap());
    assert!(safe.reached(T0 + QUIET_PERIOD_MS));
    assert!(safe.reached(T0 + STALE_AFTER_MS));
    assert!(
        !safe.reached(T0 + STALE_AFTER_MS + 1),
        "no word from the runner for longer than the staleness bound"
    );
    // A report nobody timestamped is not trusted either.
    let unstamped = CheckpointReport::from_parts(Vec::new(), Some(T0));
    assert!(!unstamped.reached(T0 + QUIET_PERIOD_MS));
    tracker.apply(Signal::TurnStarted);
}
