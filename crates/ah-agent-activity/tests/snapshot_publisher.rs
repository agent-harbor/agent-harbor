// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the activity record a runner keeps for an unplanned restart
//! (Live-Upgrades.md § The restart capture: "keeps the activity record …
//! updated on every change, and the recovery uses the last one written").
//! The publisher emits the snapshot when the record changed, and repeats it as
//! a heartbeat so the age a recovery reports for it is true.

use ah_agent_activity::{
    ActivityTracker, HEARTBEAT_MS, Observability, ParkKind, SNAPSHOT_HEARTBEAT_MS, Signal,
    SnapshotPublisher, Ui, declaration_for, record_from_snapshot,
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
    assert!(publisher.observe(&tracker, SNAPSHOT_HEARTBEAT_MS - 1).is_none());
    assert!(
        publisher.observe(&tracker, SNAPSHOT_HEARTBEAT_MS).is_some(),
        "an unchanged record is repeated so its age stays true"
    );
}

/// The snapshot is persisted and relayed in the session's event stream, so a
/// command or a queued prompt that holds a secret never reaches it as typed
/// (Live-Upgrades.md § The restart capture, Redaction). A recovery still lists
/// the work, with the secret replaced.
#[test]
fn snapshot_is_redacted_before_it_is_written() {
    let mut tracker = tracker();
    tracker.apply(Signal::BackgroundStarted {
        pid: 9,
        command: "curl -H 'Authorization: token=hunter2secret' https://x".into(),
        cwd: Some("/work".into()),
    });
    tracker.apply(Signal::QueuedInput {
        text: "deploy with API_KEY=sk-live-abcdef0123456789".into(),
    });
    tracker.apply(Signal::Screen(Ui::Menu(
        "pick token=menusecretvalue".into(),
    )));
    let mut publisher = SnapshotPublisher::new();
    let payload = publisher.observe(&tracker, 0).unwrap();
    for secret in [
        "hunter2secret",
        "sk-live-abcdef0123456789",
        "menusecretvalue",
    ] {
        assert!(!payload.contains(secret), "{secret} leaked: {payload}");
    }
    let record = record_from_snapshot(&payload).unwrap();
    let capture = ah_agent_activity::recovery_capture(
        Some((&payload, 1_000)),
        declaration_for("claude-code"),
        "2026-11-08T12:00:00Z",
        1,
        "claude",
        "2.1.312",
    );
    let json = serde_json::to_value(&capture).unwrap();
    assert_eq!(json["background"][0]["pid"], 9, "the work is still listed");
    assert!(record.turn == ah_agent_activity::Turn::Running);
}

/// An unchanged record is repeated far less often than the checkpoint
/// report: each snapshot is a durable event.
#[test]
fn snapshot_heartbeat_is_slow() {
    const { assert!(SNAPSHOT_HEARTBEAT_MS >= 5 * 60 * 1_000) };
    let tracker = tracker();
    let mut publisher = SnapshotPublisher::new();
    publisher.observe(&tracker, 0).unwrap();
    assert!(publisher.observe(&tracker, HEARTBEAT_MS * 4).is_none());
    assert!(publisher.observe(&tracker, SNAPSHOT_HEARTBEAT_MS).is_some());
}
