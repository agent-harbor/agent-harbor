// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 snapshots and the recovery capture (Live-Upgrades.md § The restart
//! capture: the last activity record, marked stale with its age, for an
//! unplanned restart), and the software names a launch passes.

use ah_agent_activity::{
    ActivityItem, ActivityRecord, Draft, Observed, declaration_for_software, record_from_snapshot,
    recovery_capture, snapshot_json,
};

fn busy_record() -> ActivityRecord {
    let mut record = ActivityRecord::idle();
    record.background = Observed::Known(vec![ActivityItem {
        source: "relay-keeper".into(),
        command: Some("tail -f /dev/null".into()),
        ..Default::default()
    }]);
    record.draft = Draft::Text("my unsent words".into());
    record
}

/// The snapshot carries the record and never the person's unsent text.
#[test]
fn snapshot_round_trips_without_the_draft() {
    let json = snapshot_json(&busy_record());
    assert!(!json.contains("my unsent words"), "{json}");
    let back = record_from_snapshot(&json).expect("a snapshot reads back");
    assert_eq!(back.background.items().len(), 1);
    assert_eq!(back.draft, Draft::Empty);
}

/// An unplanned restart uses the last snapshot, marked stale with its age.
#[test]
fn recovery_capture_marks_a_stale_snapshot_with_its_age() {
    let json = snapshot_json(&busy_record());
    let claude = declaration_for_software("claude").expect("claude is declared");
    let capture = recovery_capture(
        Some((&json, 42_000)),
        Some(claude),
        "2026-11-04T10:00:00Z",
        4,
        "claude-code",
        "2.1.312",
    );
    let value = serde_json::to_value(&capture).unwrap();
    assert_eq!(value["kind"], "session.restart.capture");
    assert_eq!(value["cause"], "recovery");
    assert_eq!(value["stale"]["age_ms"], 42_000);
    assert_eq!(value["background"][0]["command"], "tail -f /dev/null");
}

/// A session that never wrote a snapshot is captured as unobservable, never as
/// empty, and carries no stale marker.
#[test]
fn recovery_capture_without_a_snapshot_says_unobservable() {
    let capture = recovery_capture(None, None, "2026-11-04T10:00:00Z", 1, "unknown", "unknown");
    let value = serde_json::to_value(&capture).unwrap();
    assert_eq!(value["background"], "unobservable");
    assert!(value.get("stale").is_none());
}

#[test]
fn launch_software_names_map_to_their_declarations() {
    assert_eq!(
        declaration_for_software("Claude Code").unwrap().agent,
        "claude-code"
    );
    assert_eq!(declaration_for_software("codex").unwrap().agent, "codex");
    assert_eq!(
        declaration_for_software("antigravity").unwrap().agent,
        "agy"
    );
    assert!(declaration_for_software("some-other-agent").is_none());
}
