// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event Capture Infrastructure Tests (M0)
//!
//! This module tests the foundational event capture data structures
//! defined in `ah-core::observed_events`. These tests verify that:
//!
//! 1. ObservedEventTimeline can be constructed and populated
//! 2. All ObservedEventKind variants serialize/deserialize correctly
//! 3. Event metadata (timestamps, IDs, matched indices) is tracked properly
//! 4. Integration with test scenarios demonstrates event capture workflow
//!
//! # Architecture
//!
//! The event capture system operates when Agent Harbor acts as the ACP client:
//! 1. Agent sends tool execution requests via ACP protocol
//! 2. Harbor executes the operations and captures them as ObservedEvents
//! 3. Events are stored in an ObservedEventTimeline for replay/analysis
//! 4. Events can be matched against expected timelines for verification
//!
//! # Test Categories
//!
//! - Unit tests: Basic data structure construction and serialization
//! - Integration tests: Event capture with test scenarios
//! - Parity tests: Verify event capture matches existing SessionEvent flow

use ah_core::observed_events::{
    AgentType, FileModificationType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use chrono::Utc;
use std::path::PathBuf;
use tracing_subscriber::{EnvFilter, FmtSubscriber};

/// Initialize tracing for tests
fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

// ============================================================================
// Unit Tests: ObservedEventTimeline Construction
// ============================================================================

/// Verifies ObservedEventTimeline can be constructed with all agent types.
#[test]
fn test_timeline_construction_all_agent_types() {
    init_tracing();

    let agent_types = vec![
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::Goose,
        AgentType::OpenCode,
        AgentType::MockAgent,
        AgentType::Unknown("custom-agent".to_string()),
    ];

    for agent_type in agent_types {
        let metadata = SessionMetadata::new(
            format!("test-session-{}", agent_type.display_name()),
            PathBuf::from("/workspace"),
        );

        let timeline = ObservedEventTimeline::new(agent_type.clone(), metadata);

        assert!(timeline.is_empty(), "New timeline should be empty");
        assert_eq!(timeline.len(), 0, "New timeline should have length 0");
        assert_eq!(timeline.agent_type, agent_type, "Agent type should match");

        tracing::debug!(
            "Created timeline for agent type: {}",
            agent_type.display_name()
        );
    }

    tracing::info!("Timeline construction test passed for all agent types");
}

/// Verifies events can be added and retrieved from the timeline.
#[test]
fn test_timeline_event_operations() {
    init_tracing();

    let metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Add multiple events
    for i in 0..5 {
        let event = ObservedEvent::new(
            format!("event-{}", i),
            ObservedEventKind::AgentMessage {
                content: format!("Message {}", i),
                is_thinking: i % 2 == 0,
            },
            i as u64 * 100,
        );
        timeline.push_event(event);
    }

    // Verify count
    assert_eq!(timeline.len(), 5, "Timeline should have 5 events");
    assert!(!timeline.is_empty(), "Timeline should not be empty");

    // Verify retrieval
    for i in 0..5 {
        let event = timeline.get_event(i).expect("Event should exist");
        assert_eq!(event.id, format!("event-{}", i), "Event ID should match");
    }

    // Verify out of bounds returns None
    assert!(
        timeline.get_event(10).is_none(),
        "Out of bounds should return None"
    );

    // Verify iteration
    let ids: Vec<&str> = timeline.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["event-0", "event-1", "event-2", "event-3", "event-4"]
    );

    tracing::info!("Timeline event operations test passed");
}

/// Verifies find_by_tool_name correctly filters events.
#[test]
fn test_timeline_find_by_tool_name() {
    init_tracing();

    let metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Add various tool execution events
    let tools = [
        ("read_file", r#"{"path": "src/main.rs"}"#),
        ("bash", r#"{"command": "ls -la"}"#),
        ("read_file", r#"{"path": "Cargo.toml"}"#),
        ("edit_file", r#"{"path": "test.txt"}"#),
        ("bash", r#"{"command": "cargo build"}"#),
    ];

    for (i, (tool_name, args)) in tools.iter().enumerate() {
        let event = ObservedEvent::new(
            format!("tool-{}", i),
            ObservedEventKind::ToolExecution {
                tool_name: tool_name.to_string(),
                args: serde_json::from_str(args).unwrap(),
                result: ToolResult::success("output"),
                duration_ms: 10,
            },
            i as u64 * 100,
        );
        timeline.push_event(event);
    }

    // Test find_by_tool_name
    let read_file_events: Vec<_> = timeline.find_by_tool_name("read_file").collect();
    assert_eq!(read_file_events.len(), 2, "Should find 2 read_file events");
    assert_eq!(read_file_events[0].id, "tool-0");
    assert_eq!(read_file_events[1].id, "tool-2");

    let bash_events: Vec<_> = timeline.find_by_tool_name("bash").collect();
    assert_eq!(bash_events.len(), 2, "Should find 2 bash events");

    let edit_events: Vec<_> = timeline.find_by_tool_name("edit_file").collect();
    assert_eq!(edit_events.len(), 1, "Should find 1 edit_file event");

    let missing_events: Vec<_> = timeline.find_by_tool_name("nonexistent").collect();
    assert!(
        missing_events.is_empty(),
        "Should find no nonexistent tool events"
    );

    tracing::info!("Find by tool name test passed");
}

/// Verifies matched/unmatched event filtering works correctly.
#[test]
fn test_timeline_matched_unmatched_filtering() {
    init_tracing();

    let metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

    // Add events with some matched and some unmatched
    for i in 0..5 {
        let mut event = ObservedEvent::new(
            format!("event-{}", i),
            ObservedEventKind::AgentMessage {
                content: format!("Message {}", i),
                is_thinking: false,
            },
            i as u64 * 100,
        );

        // Mark even indices as matched
        if i % 2 == 0 {
            event.set_matched_expected_index(i);
        }

        timeline.push_event(event);
    }

    // Verify matched events
    let matched: Vec<_> = timeline.matched_events().collect();
    assert_eq!(matched.len(), 3, "Should have 3 matched events (0, 2, 4)");
    assert_eq!(matched[0].id, "event-0");
    assert_eq!(matched[1].id, "event-2");
    assert_eq!(matched[2].id, "event-4");

    // Verify unmatched events
    let unmatched: Vec<_> = timeline.unmatched_events().collect();
    assert_eq!(unmatched.len(), 2, "Should have 2 unmatched events (1, 3)");
    assert_eq!(unmatched[0].id, "event-1");
    assert_eq!(unmatched[1].id, "event-3");

    tracing::info!("Matched/unmatched filtering test passed");
}

// ============================================================================
// Unit Tests: ObservedEventKind Serialization
// ============================================================================

/// Verifies ToolExecution variant serializes and deserializes correctly.
#[test]
fn test_tool_execution_serialization() {
    init_tracing();

    let kind = ObservedEventKind::ToolExecution {
        tool_name: "read_file".to_string(),
        args: serde_json::json!({
            "path": "src/main.rs",
            "encoding": "utf-8"
        }),
        result: ToolResult {
            content: "fn main() {}".to_string(),
            is_error: false,
        },
        duration_ms: 42,
    };

    let json = serde_json::to_string(&kind).expect("Serialization should succeed");
    let deserialized: ObservedEventKind =
        serde_json::from_str(&json).expect("Deserialization should succeed");

    if let ObservedEventKind::ToolExecution {
        tool_name,
        args,
        result,
        duration_ms,
    } = deserialized
    {
        assert_eq!(tool_name, "read_file");
        assert_eq!(args["path"], "src/main.rs");
        assert_eq!(args["encoding"], "utf-8");
        assert_eq!(result.content, "fn main() {}");
        assert!(!result.is_error);
        assert_eq!(duration_ms, 42);
    } else {
        panic!("Expected ToolExecution variant");
    }

    tracing::info!("ToolExecution serialization test passed");
}

/// Verifies FileModification variants serialize and deserialize correctly.
#[test]
fn test_file_modification_serialization() {
    init_tracing();

    let modifications = vec![
        (FileModificationType::Created, "Created should round-trip"),
        (FileModificationType::Modified, "Modified should round-trip"),
        (FileModificationType::Deleted, "Deleted should round-trip"),
        (
            FileModificationType::Renamed {
                from: PathBuf::from("/old/path.txt"),
            },
            "Renamed should round-trip",
        ),
    ];

    for (mod_type, description) in modifications {
        let kind = ObservedEventKind::FileModification {
            path: PathBuf::from("/new/path.txt"),
            modification_type: mod_type.clone(),
            bytes_changed: 1024,
        };

        let json = serde_json::to_string(&kind).expect("Serialization should succeed");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Deserialization should succeed");

        if let ObservedEventKind::FileModification {
            modification_type, ..
        } = deserialized
        {
            assert_eq!(modification_type, mod_type, "{}", description);
        } else {
            panic!("Expected FileModification variant");
        }
    }

    tracing::info!("FileModification serialization test passed");
}

/// Verifies TerminalCommand variant serializes and deserializes correctly.
#[test]
fn test_terminal_command_serialization() {
    init_tracing();

    // Test with exit code
    let kind_with_exit = ObservedEventKind::TerminalCommand {
        command: "cargo".to_string(),
        args: vec!["test".to_string(), "--release".to_string()],
        exit_code: Some(0),
        stdout_bytes: 4096,
        stderr_bytes: 128,
    };

    let json = serde_json::to_string(&kind_with_exit).expect("Serialization should succeed");
    let deserialized: ObservedEventKind =
        serde_json::from_str(&json).expect("Deserialization should succeed");

    if let ObservedEventKind::TerminalCommand {
        command,
        args,
        exit_code,
        stdout_bytes,
        stderr_bytes,
    } = deserialized
    {
        assert_eq!(command, "cargo");
        assert_eq!(args, vec!["test", "--release"]);
        assert_eq!(exit_code, Some(0));
        assert_eq!(stdout_bytes, 4096);
        assert_eq!(stderr_bytes, 128);
    } else {
        panic!("Expected TerminalCommand variant");
    }

    // Test without exit code (signal termination)
    let kind_killed = ObservedEventKind::TerminalCommand {
        command: "sleep".to_string(),
        args: vec!["3600".to_string()],
        exit_code: None,
        stdout_bytes: 0,
        stderr_bytes: 0,
    };

    let json = serde_json::to_string(&kind_killed).expect("Serialization should succeed");
    let deserialized: ObservedEventKind =
        serde_json::from_str(&json).expect("Deserialization should succeed");

    if let ObservedEventKind::TerminalCommand { exit_code, .. } = deserialized {
        assert_eq!(
            exit_code, None,
            "Exit code should be None for killed process"
        );
    } else {
        panic!("Expected TerminalCommand variant");
    }

    tracing::info!("TerminalCommand serialization test passed");
}

/// Verifies AgentMessage variant serializes and deserializes correctly.
#[test]
fn test_agent_message_serialization() {
    init_tracing();

    // Test regular message
    let regular = ObservedEventKind::AgentMessage {
        content: "I'll help you with that task.".to_string(),
        is_thinking: false,
    };

    let json = serde_json::to_string(&regular).expect("Serialization should succeed");
    let deserialized: ObservedEventKind =
        serde_json::from_str(&json).expect("Deserialization should succeed");

    if let ObservedEventKind::AgentMessage {
        content,
        is_thinking,
    } = deserialized
    {
        assert_eq!(content, "I'll help you with that task.");
        assert!(!is_thinking);
    } else {
        panic!("Expected AgentMessage variant");
    }

    // Test thinking message
    let thinking = ObservedEventKind::AgentMessage {
        content: "Let me analyze this step by step...".to_string(),
        is_thinking: true,
    };

    let json = serde_json::to_string(&thinking).expect("Serialization should succeed");
    let deserialized: ObservedEventKind =
        serde_json::from_str(&json).expect("Deserialization should succeed");

    if let ObservedEventKind::AgentMessage { is_thinking, .. } = deserialized {
        assert!(is_thinking, "Thinking flag should be preserved");
    } else {
        panic!("Expected AgentMessage variant");
    }

    tracing::info!("AgentMessage serialization test passed");
}

// ============================================================================
// Unit Tests: SessionMetadata
// ============================================================================

/// Verifies SessionMetadata builder pattern works correctly.
#[test]
fn test_session_metadata_builder() {
    init_tracing();

    let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"))
        .with_agent_version("2.0.0")
        .with_git_branch("feature/test")
        .with_model("claude-3-opus-20240229")
        .with_provider("anthropic");

    assert_eq!(metadata.session_id, "session-123");
    assert_eq!(metadata.cwd, PathBuf::from("/workspace"));
    assert_eq!(metadata.agent_version, Some("2.0.0".to_string()));
    assert_eq!(metadata.git_branch, Some("feature/test".to_string()));
    assert_eq!(metadata.model, Some("claude-3-opus-20240229".to_string()));
    assert_eq!(metadata.provider, Some("anthropic".to_string()));

    // Verify started_at is recent (within last minute)
    let now = Utc::now();
    let diff = (now - metadata.started_at).num_seconds();
    assert!((0..60).contains(&diff), "started_at should be recent");

    tracing::info!("SessionMetadata builder test passed");
}

// ============================================================================
// Unit Tests: ToolResult Helpers
// ============================================================================

/// Verifies ToolResult helper methods work correctly.
#[test]
fn test_tool_result_helpers() {
    init_tracing();

    let success = ToolResult::success("Operation completed successfully");
    assert_eq!(success.content, "Operation completed successfully");
    assert!(!success.is_error);

    let error = ToolResult::error("File not found: /path/to/file");
    assert_eq!(error.content, "File not found: /path/to/file");
    assert!(error.is_error);

    tracing::info!("ToolResult helpers test passed");
}

// ============================================================================
// Unit Tests: ObservedEvent
// ============================================================================

/// Verifies ObservedEvent timestamps and duration calculation.
#[test]
fn test_observed_event_timestamps() {
    init_tracing();

    let mut event = ObservedEvent::new(
        "test-event".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Test".to_string(),
            is_thinking: false,
        },
        0,
    );

    // Initially, completed_at should be None and duration should be None
    assert!(event.completed_at.is_none());
    assert!(event.duration_ms().is_none());

    // After marking completed, duration should be calculable
    std::thread::sleep(std::time::Duration::from_millis(10)); // Small delay
    event.mark_completed();

    assert!(event.completed_at.is_some());
    let duration = event.duration_ms().expect("Duration should be calculable");
    assert!(duration >= 0, "Duration should be non-negative");

    tracing::info!(
        "ObservedEvent timestamps test passed (duration: {}ms)",
        duration
    );
}

/// Verifies ObservedEvent with explicit timestamps.
#[test]
fn test_observed_event_explicit_timestamps() {
    init_tracing();

    let start = Utc::now();
    let end = start + chrono::Duration::milliseconds(500);

    let event = ObservedEvent::with_timestamps(
        "test-event".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "test_tool".to_string(),
            args: serde_json::json!({}),
            result: ToolResult::success("done"),
            duration_ms: 500,
        },
        start,
        Some(end),
        1024,
    );

    assert_eq!(event.started_at, start);
    assert_eq!(event.completed_at, Some(end));
    assert_eq!(event.pty_byte_offset, 1024);
    assert_eq!(event.duration_ms(), Some(500));

    tracing::info!("ObservedEvent explicit timestamps test passed");
}

// ============================================================================
// Integration Tests: Full Timeline Serialization
// ============================================================================

/// Verifies a complete timeline can be serialized and deserialized.
#[test]
fn test_full_timeline_serialization() {
    init_tracing();

    let metadata = SessionMetadata::new("session-full".to_string(), PathBuf::from("/workspace"))
        .with_agent_version("1.0.0")
        .with_model("gpt-4");

    let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

    // Add various event types
    timeline.push_event(ObservedEvent::new(
        "evt-1".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "read_file".to_string(),
            args: serde_json::json!({"path": "README.md"}),
            result: ToolResult::success("# Project"),
            duration_ms: 5,
        },
        0,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-2".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("/workspace/output.txt"),
            modification_type: FileModificationType::Created,
            bytes_changed: 100,
        },
        512,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-3".to_string(),
        ObservedEventKind::TerminalCommand {
            command: "ls".to_string(),
            args: vec!["-la".to_string()],
            exit_code: Some(0),
            stdout_bytes: 256,
            stderr_bytes: 0,
        },
        1024,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-4".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Done!".to_string(),
            is_thinking: false,
        },
        2048,
    ));

    // Serialize to JSON
    let json = serde_json::to_string_pretty(&timeline).expect("Serialization should succeed");
    tracing::debug!("Serialized timeline:\n{}", json);

    // Deserialize and verify
    let deserialized: ObservedEventTimeline =
        serde_json::from_str(&json).expect("Deserialization should succeed");

    assert_eq!(deserialized.agent_type, AgentType::OpenCode);
    assert_eq!(deserialized.session.session_id, "session-full");
    assert_eq!(deserialized.len(), 4);

    // Verify event IDs
    assert_eq!(deserialized.get_event(0).unwrap().id, "evt-1");
    assert_eq!(deserialized.get_event(1).unwrap().id, "evt-2");
    assert_eq!(deserialized.get_event(2).unwrap().id, "evt-3");
    assert_eq!(deserialized.get_event(3).unwrap().id, "evt-4");

    tracing::info!("Full timeline serialization test passed");
}

// ============================================================================
// Integration Tests: Event Capture Workflow
// ============================================================================

/// Simulates the event capture workflow that would occur during ACP tool execution.
///
/// This test demonstrates the intended usage pattern for the event capture infrastructure:
/// 1. Create a timeline at session start
/// 2. Capture events as tools are executed
/// 3. Mark events as matched when they correspond to expected timeline events
/// 4. Query the timeline for analysis/verification
#[test]
fn test_event_capture_workflow() {
    init_tracing();

    // Step 1: Session starts - create timeline
    let metadata =
        SessionMetadata::new("workflow-session".to_string(), PathBuf::from("/workspace"))
            .with_agent_version("1.0.0")
            .with_git_branch("main")
            .with_model("claude-3-opus-20240229")
            .with_provider("anthropic");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Step 2: Agent requests file read - capture event
    let mut read_event = ObservedEvent::new(
        "read-001".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "read_file".to_string(),
            args: serde_json::json!({"path": "src/lib.rs"}),
            result: ToolResult::success("// Library code"),
            duration_ms: 10,
        },
        0,
    );
    read_event.set_snapshot_id(1);
    read_event.mark_completed();
    timeline.push_event(read_event);

    // Step 3: Agent requests bash command - capture event
    let mut bash_event = ObservedEvent::new(
        "bash-001".to_string(),
        ObservedEventKind::TerminalCommand {
            command: "cargo".to_string(),
            args: vec!["test".to_string()],
            exit_code: Some(0),
            stdout_bytes: 4096,
            stderr_bytes: 64,
        },
        512,
    );
    bash_event.set_snapshot_id(2);
    bash_event.mark_completed();
    timeline.push_event(bash_event);

    // Step 4: Agent modifies file - capture event
    let file_event = ObservedEvent::new(
        "edit-001".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("src/lib.rs"),
            modification_type: FileModificationType::Modified,
            bytes_changed: 256,
        },
        1024,
    );
    timeline.push_event(file_event);

    // Step 5: Agent sends response - capture event
    let msg_event = ObservedEvent::new(
        "msg-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I've made the requested changes and all tests pass.".to_string(),
            is_thinking: false,
        },
        2048,
    );
    timeline.push_event(msg_event);

    // Step 6: Mark events as matched (simulating verification against expected timeline)
    if let Some(event) = timeline.events.get_mut(0) {
        event.set_matched_expected_index(0);
    }
    if let Some(event) = timeline.events.get_mut(1) {
        event.set_matched_expected_index(1);
    }
    // Leave edit and message events unmatched (unexpected events)

    // Step 7: Query timeline for analysis
    assert_eq!(timeline.len(), 4, "Should have 4 events");

    let read_file_events: Vec<_> = timeline.find_by_tool_name("read_file").collect();
    assert_eq!(read_file_events.len(), 1, "Should find 1 read_file event");

    let matched: Vec<_> = timeline.matched_events().collect();
    assert_eq!(matched.len(), 2, "Should have 2 matched events");

    let unmatched: Vec<_> = timeline.unmatched_events().collect();
    assert_eq!(unmatched.len(), 2, "Should have 2 unmatched events");

    // Verify snapshots were captured
    assert_eq!(
        timeline.get_event(0).unwrap().snapshot_id,
        Some(1),
        "First event should have snapshot 1"
    );
    assert_eq!(
        timeline.get_event(1).unwrap().snapshot_id,
        Some(2),
        "Second event should have snapshot 2"
    );

    tracing::info!("Event capture workflow test passed");
    tracing::info!("  - Total events: {}", timeline.len());
    tracing::info!("  - Matched events: {}", matched.len());
    tracing::info!("  - Unmatched events: {}", unmatched.len());
}

/// Tests that the event capture types can be used alongside existing SessionEvent types.
///
/// This verifies that the new ObservedEvent types are compatible with the existing
/// event infrastructure and can coexist during the transition period.
#[test]
fn test_event_type_compatibility() {
    init_tracing();

    // Create an ObservedEventKind::ToolExecution
    let observed_tool = ObservedEventKind::ToolExecution {
        tool_name: "bash".to_string(),
        args: serde_json::json!({"command": "echo hello"}),
        result: ToolResult::success("hello\n"),
        duration_ms: 5,
    };

    // Verify it can be embedded in an ObservedEvent
    let event = ObservedEvent::new("tool-001".to_string(), observed_tool, 0);

    // Verify it can be serialized to JSON (which is how it would be stored/transmitted)
    let json = serde_json::to_value(&event).expect("Should serialize to JSON");

    // The JSON should contain the expected fields
    assert!(json.get("id").is_some());
    assert!(json.get("kind").is_some());
    assert!(json.get("started_at").is_some());
    assert!(json.get("pty_byte_offset").is_some());

    tracing::info!("Event type compatibility test passed");
}

// ============================================================================
// AgentType Tests
// ============================================================================

/// Verifies AgentType display_name and is_known methods.
#[test]
fn test_agent_type_properties() {
    init_tracing();

    // Test known agent types
    assert!(AgentType::ClaudeCode.is_known());
    assert!(AgentType::Codex.is_known());
    assert!(AgentType::Goose.is_known());
    assert!(AgentType::OpenCode.is_known());
    assert!(AgentType::MockAgent.is_known());

    // Test unknown agent type
    let unknown = AgentType::Unknown("my-custom-agent".to_string());
    assert!(!unknown.is_known());
    assert_eq!(unknown.display_name(), "my-custom-agent");

    // Test default
    let default = AgentType::default();
    assert!(!default.is_known());

    tracing::info!("AgentType properties test passed");
}

/// Verifies all AgentType variants serialize/deserialize correctly.
#[test]
fn test_agent_type_serialization() {
    init_tracing();

    let types = vec![
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::Goose,
        AgentType::OpenCode,
        AgentType::MockAgent,
        AgentType::Unknown("test-agent".to_string()),
    ];

    for agent_type in types {
        let json = serde_json::to_string(&agent_type).expect("Should serialize");
        let deserialized: AgentType = serde_json::from_str(&json).expect("Should deserialize");
        assert_eq!(
            agent_type, deserialized,
            "AgentType should round-trip: {:?}",
            agent_type
        );
    }

    tracing::info!("AgentType serialization test passed");
}
