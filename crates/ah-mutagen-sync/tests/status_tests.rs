// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for status parsing.
//!
//! These tests verify:
//! - Parsing of Mutagen JSON status output
//! - Parsing of Mutagen text status output
//! - SyncState detection from status strings
//! - Conflict detection and reporting

use ah_mutagen_sync::status::{
    parse_status_json, parse_status_text, EndpointStatus, SyncState, SyncStatus,
};
use chrono::Utc;

/// Test parsing JSON output with watching status.
#[test]
fn test_parse_json_watching() {
    let json = r#"{
        "sessions": [
            {
                "identifier": "session-123",
                "name": "linux-vm",
                "status": "Watching for changes",
                "alpha": {
                    "connected": true,
                    "stagingStatus": {
                        "files": 0,
                        "totalSize": 0
                    }
                },
                "beta": {
                    "connected": true,
                    "stagingStatus": {
                        "files": 0,
                        "totalSize": 0
                    }
                },
                "conflicts": []
            }
        ]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].name, "linux-vm");
    assert_eq!(statuses[0].state, SyncState::Watching);
    assert!(statuses[0].conflicts.is_empty());
    assert!(statuses[0].is_healthy());
}

/// Test parsing JSON output with syncing status.
#[test]
fn test_parse_json_syncing() {
    let json = r#"{
        "sessions": [
            {
                "name": "vm1",
                "status": "Staging changes (10 files)",
                "alpha": {
                    "connected": true,
                    "stagingStatus": {
                        "files": 10,
                        "totalSize": 102400
                    }
                },
                "beta": {
                    "connected": true
                },
                "conflicts": []
            }
        ]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].state, SyncState::Syncing);

    let alpha = statuses[0].alpha_status.as_ref().unwrap();
    assert!(alpha.connected);
    assert_eq!(alpha.staged_files, 10);
    assert_eq!(alpha.staged_bytes, 102400);
}

/// Test parsing JSON output with conflicts.
#[test]
fn test_parse_json_conflicts() {
    let json = r#"{
        "sessions": [
            {
                "name": "linux-vm",
                "status": "Watching for changes",
                "conflicts": [
                    {"path": "src/main.rs"},
                    {"path": "Cargo.toml"},
                    {"path": "README.md"}
                ]
            }
        ]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].state, SyncState::Conflicted);
    assert_eq!(statuses[0].conflicts.len(), 3);
    assert!(statuses[0].conflicts.contains(&"src/main.rs".to_string()));
    assert!(statuses[0].conflicts.contains(&"Cargo.toml".to_string()));
    assert!(statuses[0].conflicts.contains(&"README.md".to_string()));
    assert!(statuses[0].has_conflicts());
    assert!(!statuses[0].is_healthy());
}

/// Test parsing JSON output with disconnected endpoint.
#[test]
fn test_parse_json_disconnected() {
    let json = r#"{
        "sessions": [
            {
                "name": "vm1",
                "status": "Connecting to beta...",
                "alpha": {"connected": true},
                "beta": {"connected": false},
                "conflicts": []
            }
        ]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].state, SyncState::Disconnected);

    let beta = statuses[0].beta_status.as_ref().unwrap();
    assert!(!beta.connected);
}

/// Test parsing JSON output with multiple sessions.
#[test]
fn test_parse_json_multiple_sessions() {
    let json = r#"{
        "sessions": [
            {
                "name": "linux-vm",
                "status": "Watching for changes",
                "conflicts": []
            },
            {
                "name": "macos-vm",
                "status": "Scanning files",
                "conflicts": []
            },
            {
                "name": "windows-vm",
                "status": "Paused",
                "conflicts": []
            }
        ]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    assert_eq!(statuses.len(), 3);

    assert_eq!(statuses[0].name, "linux-vm");
    assert_eq!(statuses[0].state, SyncState::Watching);

    assert_eq!(statuses[1].name, "macos-vm");
    assert_eq!(statuses[1].state, SyncState::Syncing);

    assert_eq!(statuses[2].name, "windows-vm");
    assert_eq!(statuses[2].state, SyncState::Paused);
}

/// Test parsing empty JSON sessions.
#[test]
fn test_parse_json_empty_sessions() {
    let json = r#"{"sessions": []}"#;
    let statuses = parse_status_json(json).unwrap();
    assert!(statuses.is_empty());
}

/// Test parsing malformed JSON returns error.
#[test]
fn test_parse_json_malformed() {
    let json = r#"{ invalid json"#;
    let result = parse_status_json(json);
    assert!(result.is_err());
}

/// Test parsing text output with watching status.
#[test]
fn test_parse_text_watching() {
    let text = r#"
linux-vm:
    Status: Watching for changes
"#;

    let statuses = parse_status_text(text).unwrap();

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].name, "linux-vm");
    assert_eq!(statuses[0].state, SyncState::Watching);
}

/// Test parsing text output with multiple sessions.
#[test]
fn test_parse_text_multiple_sessions() {
    let text = r#"
linux-vm:
    Status: Watching for changes

macos-vm:
    Status: Scanning files

windows-vm:
    Status: Paused
"#;

    let statuses = parse_status_text(text).unwrap();

    assert_eq!(statuses.len(), 3);
    assert_eq!(statuses[0].name, "linux-vm");
    assert_eq!(statuses[1].name, "macos-vm");
    assert_eq!(statuses[2].name, "windows-vm");
}

/// Test parsing text output with conflicts.
#[test]
fn test_parse_text_conflicts() {
    let text = r#"
linux-vm:
    Status: Conflicts detected
    Conflicts:
    - src/main.rs
    - Cargo.toml
"#;

    let statuses = parse_status_text(text).unwrap();

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].state, SyncState::Conflicted);
    assert_eq!(statuses[0].conflicts.len(), 2);
}

/// Test parsing empty text output.
#[test]
fn test_parse_text_empty() {
    let text = "";
    let statuses = parse_status_text(text).unwrap();
    assert!(statuses.is_empty());
}

/// Test SyncState::is_healthy.
#[test]
fn test_sync_state_is_healthy() {
    assert!(SyncState::Watching.is_healthy());
    assert!(SyncState::Syncing.is_healthy());
    assert!(!SyncState::Paused.is_healthy());
    assert!(!SyncState::Conflicted.is_healthy());
    assert!(!SyncState::Disconnected.is_healthy());
    assert!(!SyncState::Error("test".to_string()).is_healthy());
}

/// Test SyncState::needs_attention.
#[test]
fn test_sync_state_needs_attention() {
    assert!(!SyncState::Watching.needs_attention());
    assert!(!SyncState::Syncing.needs_attention());
    assert!(!SyncState::Paused.needs_attention());
    assert!(SyncState::Conflicted.needs_attention());
    assert!(SyncState::Disconnected.needs_attention());
    assert!(SyncState::Error("error".to_string()).needs_attention());
}

/// Test SyncState::is_active.
#[test]
fn test_sync_state_is_active() {
    assert!(!SyncState::Watching.is_active());
    assert!(SyncState::Syncing.is_active());
    assert!(!SyncState::Paused.is_active());
    assert!(!SyncState::Conflicted.is_active());
}

/// Test SyncState display formatting.
#[test]
fn test_sync_state_display() {
    assert_eq!(SyncState::Watching.to_string(), "watching");
    assert_eq!(SyncState::Syncing.to_string(), "syncing");
    assert_eq!(SyncState::Paused.to_string(), "paused");
    assert_eq!(SyncState::Conflicted.to_string(), "conflicted");
    assert_eq!(SyncState::Disconnected.to_string(), "disconnected");
    assert_eq!(
        SyncState::Error("connection failed".to_string()).to_string(),
        "error: connection failed"
    );
}

/// Test SyncState description.
#[test]
fn test_sync_state_description() {
    assert_eq!(SyncState::Watching.description(), "Watching for changes");
    assert_eq!(SyncState::Syncing.description(), "Synchronizing changes");
    assert_eq!(SyncState::Paused.description(), "Paused");
    assert_eq!(SyncState::Conflicted.description(), "Has conflicts");
    assert_eq!(SyncState::Disconnected.description(), "Disconnected");
    assert_eq!(
        SyncState::Error("test error".to_string()).description(),
        "Error: test error"
    );
}

/// Test SyncStatus constructors.
#[test]
fn test_sync_status_constructors() {
    let watching = SyncStatus::watching("vm1");
    assert_eq!(watching.name, "vm1");
    assert_eq!(watching.state, SyncState::Watching);
    assert!(watching.conflicts.is_empty());
    assert!(watching.is_healthy());

    let disconnected = SyncStatus::disconnected("vm2");
    assert_eq!(disconnected.name, "vm2");
    assert_eq!(disconnected.state, SyncState::Disconnected);
    assert!(!disconnected.is_healthy());

    let error = SyncStatus::error("vm3", "connection timeout");
    assert_eq!(error.name, "vm3");
    assert!(matches!(error.state, SyncState::Error(_)));

    let conflicted = SyncStatus::conflicted("vm4", vec!["file.txt".to_string()]);
    assert_eq!(conflicted.name, "vm4");
    assert_eq!(conflicted.state, SyncState::Conflicted);
    assert!(conflicted.has_conflicts());
}

/// Test SyncStatus with_endpoints.
#[test]
fn test_sync_status_with_endpoints() {
    let status = SyncStatus::watching("vm1").with_endpoints(
        Some(EndpointStatus::connected().with_staged(5, 1024)),
        Some(EndpointStatus::connected()),
    );

    let alpha = status.alpha_status.as_ref().unwrap();
    assert!(alpha.connected);
    assert_eq!(alpha.staged_files, 5);
    assert_eq!(alpha.staged_bytes, 1024);

    let beta = status.beta_status.as_ref().unwrap();
    assert!(beta.connected);
    assert_eq!(beta.staged_files, 0);
}

/// Test SyncStatus with_last_sync.
#[test]
fn test_sync_status_with_last_sync() {
    let now = Utc::now();
    let status = SyncStatus::watching("vm1").with_last_sync(now);

    assert_eq!(status.last_sync, Some(now));
}

/// Test EndpointStatus constructors.
#[test]
fn test_endpoint_status_constructors() {
    let connected = EndpointStatus::connected();
    assert!(connected.connected);
    assert_eq!(connected.staged_files, 0);
    assert_eq!(connected.staged_bytes, 0);

    let disconnected = EndpointStatus::disconnected();
    assert!(!disconnected.connected);
}

/// Test EndpointStatus with_staged.
#[test]
fn test_endpoint_status_with_staged() {
    let status = EndpointStatus::connected().with_staged(100, 1048576);
    assert_eq!(status.staged_files, 100);
    assert_eq!(status.staged_bytes, 1048576);
}

/// Test SyncStatus serde roundtrip.
#[test]
fn test_sync_status_serde_roundtrip() {
    let status = SyncStatus::conflicted("test-vm", vec!["file1.txt".to_string()])
        .with_last_sync(Utc::now())
        .with_endpoints(
            Some(EndpointStatus::connected().with_staged(10, 2048)),
            Some(EndpointStatus::disconnected()),
        );

    let json = serde_json::to_string(&status).unwrap();
    let parsed: SyncStatus = serde_json::from_str(&json).unwrap();

    assert_eq!(status.name, parsed.name);
    assert_eq!(status.conflicts, parsed.conflicts);
    assert!(parsed.alpha_status.is_some());
    assert!(parsed.beta_status.is_some());
}

/// Test various status strings map to correct states.
#[test]
fn test_status_string_mapping() {
    let test_cases = vec![
        ("Watching for changes", SyncState::Watching),
        ("watching", SyncState::Watching),
        ("Scanning files", SyncState::Syncing),
        ("Staging changes", SyncState::Syncing),
        ("Transitioning", SyncState::Syncing),
        ("Saving", SyncState::Syncing),
        ("Paused", SyncState::Paused),
        ("Connecting...", SyncState::Disconnected),
        ("Disconnected", SyncState::Disconnected),
        ("Halted", SyncState::Disconnected),
    ];

    for (status_str, expected_state) in test_cases {
        let json = format!(
            r#"{{"sessions": [{{"name": "test", "status": "{}", "conflicts": []}}]}}"#,
            status_str
        );
        let statuses = parse_status_json(&json).unwrap();
        assert_eq!(
            statuses[0].state, expected_state,
            "Status '{}' should map to {:?}",
            status_str, expected_state
        );
    }
}

/// Test that conflicts override status string interpretation.
#[test]
fn test_conflicts_override_status() {
    let json = r#"{
        "sessions": [{
            "name": "test",
            "status": "Watching for changes",
            "conflicts": [{"path": "file.txt"}]
        }]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    // Even though status says "Watching", conflicts should take precedence
    assert_eq!(statuses[0].state, SyncState::Conflicted);
}

/// Test JSON with missing optional fields.
#[test]
fn test_parse_json_missing_optional_fields() {
    let json = r#"{
        "sessions": [{
            "name": "minimal-session"
        }]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].name, "minimal-session");
    // Should default to disconnected when status is missing
    assert_eq!(statuses[0].state, SyncState::Disconnected);
    assert!(statuses[0].conflicts.is_empty());
    assert!(statuses[0].alpha_status.is_none());
    assert!(statuses[0].beta_status.is_none());
}

/// Test using identifier when name is missing.
#[test]
fn test_parse_json_uses_identifier_as_fallback() {
    let json = r#"{
        "sessions": [{
            "identifier": "session-abc123",
            "status": "Watching"
        }]
    }"#;

    let statuses = parse_status_json(json).unwrap();

    assert_eq!(statuses[0].name, "session-abc123");
}
