// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the activity record a runner keeps for an unplanned restart
//! (Live-Upgrades.md § The restart capture: "keeps the activity record …
//! updated on every change, and the recovery uses the last one written").
//! The publisher emits the snapshot when the record changed, and repeats it as
//! a heartbeat so the age a recovery reports for it is true.

use ah_agent_activity::{
    ActivityTracker, HEARTBEAT_MS, Observability, ParkKind, Signal, SnapshotPublisher, Ui,
    record_from_snapshot,
};

fn tracker() -> ActivityTracker {
    let mut tracker = ActivityTracker::new(Observability::all());
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    tracker
}

#[test]
fn snapshot_is_published_on_change_only() {
    let mut tracker = tracker();
    let mut publisher = SnapshotPublisher::new();
    let first = publisher.observe(&tracker, 1_000).expect("the first look publishes");
    assert_eq!(
        record_from_snapshot(&first).expect("it parses back").turn,
        ah_agent_activity::Turn::Running
    );
    assert!(publisher.observe(&tracker, 2_000).is_none());

    tracker.apply(Signal::BackgroundStarted {
        pid: 4242,
        command: "just serve".into(),
        cwd: Some("/work".into()),
    });
    let changed = publisher.observe(&tracker, 3_000).expect("background work changes it");
    assert!(changed.contains("just serve"));
    tracker.apply(Signal::Parked(ParkKind::TurnEnded));
    assert!(publisher.observe(&tracker, 4_000).is_some());
}

#[test]
fn snapshot_is_repeated_as_a_heartbeat() {
    let tracker = tracker();
    let mut publisher = SnapshotPublisher::new();
    publisher.observe(&tracker, 0).unwrap();
    assert!(publisher.observe(&tracker, HEARTBEAT_MS - 1).is_none());
    assert!(
        publisher.observe(&tracker, HEARTBEAT_MS).is_some(),
        "an unchanged record is repeated so its age stays true"
    );
}
