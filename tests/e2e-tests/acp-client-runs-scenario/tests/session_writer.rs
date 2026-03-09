// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for MockAgentSessionWriter (M3)
//!
//! This module tests the complete session file generation workflow:
//!
//! 1. Run mock-agent against llm-api-proxy with a scenario
//! 2. Capture the ObservedEventTimeline from the session
//! 3. Use MockAgentSessionWriter to generate session files
//! 4. Verify the generated JSONL content is correct
//!
//! # Architecture
//!
//! The tests use LocalTaskHarness to:
//! - Launch mock-agent with scenario file
//! - Collect SessionEvents via task_events_receiver()
//! - Convert SessionEvents to TestEvents
//! - Build ObservedEventTimeline for session writer testing
//!
//! # Test Coverage
//!
//! - Session file generation from ObservedEventTimeline
//! - JSONL format correctness (parsing, structure)
//! - Message ordering preservation
//! - Tool execution entries (name, args, result)
//! - Agent message entries (content, is_thinking flag)
//! - File modification entries
//! - Terminal command entries
//! - trim_session_file functionality
//! - inject_message functionality
//! - Edge cases (empty timeline, single event, out-of-bounds)

use ah_core::AgentSessionWriter;
use ah_core::observed_events::{
    AgentType, FileModificationType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use mock_agent::{MockAgentSessionWriter, SessionEntry};
use std::path::PathBuf;
use tempfile::TempDir;
use tracing_subscriber::{EnvFilter, FmtSubscriber};

/// Initialize tracing for tests.
fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Create a comprehensive test timeline with various event types.
///
/// This timeline simulates a realistic agent session with:
/// - Tool execution (read_file)
/// - Agent message (thinking)
/// - Tool execution (bash command)
/// - File modification
/// - Terminal command
/// - Agent message (final response)
fn create_comprehensive_test_timeline() -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "e2e-session-writer-test".to_string(),
        PathBuf::from("/workspace/test-project"),
    )
    .with_agent_version("mock-agent-1.0.0")
    .with_model("test-model")
    .with_provider("test-provider")
    .with_git_branch("main");

    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

    // Event 1: Tool execution - read_file
    timeline.push_event(ObservedEvent::new(
        "evt-001".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "read_file".to_string(),
            args: serde_json::json!({
                "path": "src/main.rs",
                "encoding": "utf-8"
            }),
            result: ToolResult::success("fn main() {\n    println!(\"Hello, world!\");\n}"),
            duration_ms: 15,
        },
        0,
    ));

    // Event 2: Agent message - thinking
    timeline.push_event(ObservedEvent::new(
        "evt-002".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I need to analyze this code and understand its structure.".to_string(),
            is_thinking: true,
        },
        100,
    ));

    // Event 3: Tool execution - bash command
    timeline.push_event(ObservedEvent::new(
        "evt-003".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "bash".to_string(),
            args: serde_json::json!({
                "command": "cargo test --no-run",
                "timeout": 60
            }),
            result: ToolResult::success("Compiling test-project v0.1.0\n    Finished test"),
            duration_ms: 5000,
        },
        200,
    ));

    // Event 4: File modification
    timeline.push_event(ObservedEvent::new(
        "evt-004".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("src/lib.rs"),
            modification_type: FileModificationType::Modified,
            bytes_changed: 256,
        },
        300,
    ));

    // Event 5: Terminal command
    timeline.push_event(ObservedEvent::new(
        "evt-005".to_string(),
        ObservedEventKind::TerminalCommand {
            command: "git".to_string(),
            args: vec!["status".to_string(), "--short".to_string()],
            exit_code: Some(0),
            stdout_bytes: 128,
            stderr_bytes: 0,
        },
        400,
    ));

    // Event 6: Agent message - final response
    timeline.push_event(ObservedEvent::new(
        "evt-006".to_string(),
        ObservedEventKind::AgentMessage {
            content:
                "I have completed the analysis. The code compiles successfully and all tests pass."
                    .to_string(),
            is_thinking: false,
        },
        500,
    ));

    timeline
}

// ============================================================================
// Unit-style Tests: MockAgentSessionWriter Core Functionality
// ============================================================================

/// Test generating a complete session file from ObservedEventTimeline.
///
/// Verifies:
/// - All events are serialized to JSONL format
/// - Correct MIME type
/// - Valid checksum
/// - Content can be parsed back
#[test]
fn test_generate_complete_session_file() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    // Generate session file with all events
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    // Verify basic properties
    assert_eq!(content.mime_type, "application/x-jsonlines");
    assert!(!content.is_empty());
    assert!(content.verify_checksum());

    // Parse and verify content
    let content_str = content.as_str().expect("Content should be valid UTF-8");
    let lines: Vec<&str> = content_str.lines().collect();

    // Should have 6 events
    assert_eq!(lines.len(), 6, "Expected 6 events, got {}", lines.len());

    tracing::info!(
        "Generated session file: {} bytes, {} lines",
        content.len(),
        lines.len()
    );
}

/// Test that session entries contain correct tool execution data.
///
/// Verifies:
/// - Tool name is preserved
/// - Arguments are preserved
/// - Result content and error flag are correct
/// - Timestamps are formatted correctly
#[test]
fn test_tool_execution_entry_structure() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // First event should be tool execution (read_file)
    let first_entry: SessionEntry =
        serde_json::from_str(lines[0]).expect("Failed to parse first entry");

    match first_entry {
        SessionEntry::ToolExecution {
            tool_name,
            args,
            result,
            timestamp,
        } => {
            assert_eq!(tool_name, "read_file");
            assert_eq!(args["path"], "src/main.rs");
            assert_eq!(args["encoding"], "utf-8");
            assert!(!result.is_error);
            assert!(result.content.contains("Hello, world!"));
            // Timestamp should be ISO 8601 format
            assert!(
                timestamp.contains("T"),
                "Timestamp should be ISO 8601 format"
            );
            assert!(timestamp.ends_with("Z"), "Timestamp should be UTC");
        }
        other => panic!("Expected ToolExecution, got {:?}", other),
    }

    // Third event should be another tool execution (bash)
    let bash_entry: SessionEntry =
        serde_json::from_str(lines[2]).expect("Failed to parse third entry");

    match bash_entry {
        SessionEntry::ToolExecution {
            tool_name,
            args,
            result,
            ..
        } => {
            assert_eq!(tool_name, "bash");
            assert_eq!(args["command"], "cargo test --no-run");
            assert_eq!(args["timeout"], 60);
            assert!(!result.is_error);
        }
        other => panic!("Expected ToolExecution for bash, got {:?}", other),
    }
}

/// Test that session entries contain correct agent message data.
///
/// Verifies:
/// - Content is preserved
/// - is_thinking flag is correct for thinking vs regular messages
/// - Timestamps are formatted correctly
#[test]
fn test_agent_message_entry_structure() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Second event should be agent message (thinking)
    let thinking_entry: SessionEntry =
        serde_json::from_str(lines[1]).expect("Failed to parse thinking entry");

    match thinking_entry {
        SessionEntry::AgentMessage {
            content,
            is_thinking,
            timestamp,
        } => {
            assert!(content.contains("analyze this code"));
            assert!(is_thinking, "Should be marked as thinking");
            assert!(timestamp.contains("T"));
        }
        other => panic!("Expected AgentMessage for thinking, got {:?}", other),
    }

    // Last event should be agent message (not thinking)
    let response_entry: SessionEntry =
        serde_json::from_str(lines[5]).expect("Failed to parse response entry");

    match response_entry {
        SessionEntry::AgentMessage {
            content,
            is_thinking,
            ..
        } => {
            assert!(content.contains("completed the analysis"));
            assert!(!is_thinking, "Should NOT be marked as thinking");
        }
        other => panic!("Expected AgentMessage for response, got {:?}", other),
    }
}

/// Test that session entries contain correct file modification data.
///
/// Verifies:
/// - Path is preserved
/// - Modification type is correct
/// - Bytes changed is preserved
#[test]
fn test_file_modification_entry_structure() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Fourth event should be file modification
    let file_entry: SessionEntry =
        serde_json::from_str(lines[3]).expect("Failed to parse file modification entry");

    match file_entry {
        SessionEntry::FileModification {
            path,
            modification_type,
            bytes_changed,
            timestamp,
        } => {
            assert_eq!(path, "src/lib.rs");
            assert_eq!(modification_type, "modified");
            assert_eq!(bytes_changed, 256);
            assert!(timestamp.contains("T"));
        }
        other => panic!("Expected FileModification, got {:?}", other),
    }
}

/// Test that session entries contain correct terminal command data.
///
/// Verifies:
/// - Command is preserved
/// - Args are preserved
/// - Exit code is correct
#[test]
fn test_terminal_command_entry_structure() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Fifth event should be terminal command
    let terminal_entry: SessionEntry =
        serde_json::from_str(lines[4]).expect("Failed to parse terminal command entry");

    match terminal_entry {
        SessionEntry::TerminalCommand {
            command,
            args,
            exit_code,
            timestamp,
        } => {
            assert_eq!(command, "git");
            assert_eq!(args, vec!["status", "--short"]);
            assert_eq!(exit_code, Some(0));
            assert!(timestamp.contains("T"));
        }
        other => panic!("Expected TerminalCommand, got {:?}", other),
    }
}

/// Test message ordering is preserved in generated session file.
///
/// Verifies:
/// - Events appear in the same order as the timeline
/// - No events are reordered or lost
#[test]
fn test_message_ordering_preservation() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Verify order by checking event types
    let entry_types: Vec<String> = lines
        .iter()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            entry["type"].as_str().unwrap().to_string()
        })
        .collect();

    assert_eq!(
        entry_types,
        vec![
            "tool_execution",
            "agent_message",
            "tool_execution",
            "file_modification",
            "terminal_command",
            "agent_message"
        ]
    );

    tracing::info!("Event ordering verified: {:?}", entry_types);
}

// ============================================================================
// Tests: Partial Session Generation (up_to_event_index)
// ============================================================================

/// Test generating session file with partial events (up_to_event_index).
///
/// Verifies:
/// - Only events up to the specified index are included
/// - Checksum is valid for partial content
#[test]
fn test_generate_partial_session() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    // Generate with only first 3 events
    let content = writer
        .generate_session_file(&timeline, 3, &timeline.session)
        .expect("Failed to generate partial session");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    assert_eq!(lines.len(), 3, "Expected 3 events in partial session");
    assert!(content.verify_checksum());

    // Verify first 3 events are present
    let entry_types: Vec<String> = lines
        .iter()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            entry["type"].as_str().unwrap().to_string()
        })
        .collect();

    assert_eq!(
        entry_types,
        vec!["tool_execution", "agent_message", "tool_execution"]
    );
}

/// Test generating session with single event.
#[test]
fn test_generate_single_event_session() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, 1, &timeline.session)
        .expect("Failed to generate single event session");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    assert_eq!(lines.len(), 1);
    assert!(content.verify_checksum());
}

/// Test generating empty session (zero events).
#[test]
fn test_generate_empty_session() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    assert!(content.is_empty());
    assert!(content.verify_checksum());
}

/// Test error handling for out-of-bounds event index.
#[test]
fn test_generate_out_of_bounds_error() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let result = writer.generate_session_file(&timeline, 100, &timeline.session);

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("out of bounds"));
}

// ============================================================================
// Tests: trim_session_file Functionality
// ============================================================================

/// Test trimming an existing session file to a specific event boundary.
///
/// Verifies:
/// - File is read and parsed correctly
/// - Only events up to the boundary are kept
/// - Checksum is recomputed correctly
#[test]
fn test_trim_session_file() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    // First generate a full session file
    let full_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate full session");

    // Write to temp file
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_file = temp_dir.path().join("session.jsonl");
    std::fs::write(&session_file, &full_content.bytes).expect("Failed to write temp file");

    // Trim to first 4 events
    let trimmed = writer
        .trim_session_file(&session_file, 4, &timeline)
        .expect("Failed to trim session file");

    // Verify trimmed content
    let trimmed_str = trimmed.as_str().expect("Should be valid UTF-8");
    let lines: Vec<&str> = trimmed_str.lines().collect();

    assert_eq!(lines.len(), 4, "Should have 4 events after trimming");
    assert!(trimmed.verify_checksum());

    // Verify the events are the first 4
    let entry_types: Vec<String> = lines
        .iter()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            entry["type"].as_str().unwrap().to_string()
        })
        .collect();

    assert_eq!(
        entry_types,
        vec![
            "tool_execution",
            "agent_message",
            "tool_execution",
            "file_modification"
        ]
    );

    tracing::info!("trim_session_file test passed: {} -> {} events", 6, 4);
}

/// Test trimming to zero events.
#[test]
fn test_trim_to_zero_events() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let full_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate full session");

    let temp_dir = TempDir::new().unwrap();
    let session_file = temp_dir.path().join("session.jsonl");
    std::fs::write(&session_file, &full_content.bytes).unwrap();

    // Trim to zero events
    let trimmed = writer
        .trim_session_file(&session_file, 0, &timeline)
        .expect("Failed to trim to zero");

    assert!(trimmed.is_empty());
    assert!(trimmed.verify_checksum());
}

/// Test trimming with more events requested than available.
#[test]
fn test_trim_more_than_available() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    // Generate partial session (3 events)
    let partial_content = writer
        .generate_session_file(&timeline, 3, &timeline.session)
        .expect("Failed to generate partial session");

    let temp_dir = TempDir::new().unwrap();
    let session_file = temp_dir.path().join("session.jsonl");
    std::fs::write(&session_file, &partial_content.bytes).unwrap();

    // Try to trim to 10 events (more than available)
    let trimmed = writer
        .trim_session_file(&session_file, 10, &timeline)
        .expect("Should handle gracefully");

    let trimmed_str = trimmed.as_str().unwrap();
    let lines: Vec<&str> = trimmed_str.lines().collect();

    // Should get minimum of file entries and requested
    assert_eq!(lines.len(), 3);
}

/// Test error when trimming non-existent file.
#[test]
fn test_trim_nonexistent_file_error() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let result = writer.trim_session_file(
        &PathBuf::from("/nonexistent/path/session.jsonl"),
        5,
        &timeline,
    );

    assert!(result.is_err());
}

// ============================================================================
// Tests: inject_message Functionality
// ============================================================================

/// Test injecting a user message into session content.
///
/// Verifies:
/// - User message is appended to the content
/// - Checksum is updated correctly
/// - Message can be parsed as valid JSONL entry
#[test]
fn test_inject_message() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    // Generate a session file
    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let original_len = content.len();
    let original_checksum = content.checksum.clone();

    // Inject a user message
    writer
        .inject_message(&mut content, "Please continue with the next step.")
        .expect("Failed to inject message");

    // Verify content grew
    assert!(content.len() > original_len);

    // Verify checksum changed and is valid
    assert_ne!(content.checksum, original_checksum);
    assert!(content.verify_checksum());

    // Parse and verify the injected message
    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    assert_eq!(lines.len(), 7, "Should have 7 events after injection");

    // Last event should be the injected user message
    let last_entry: SessionEntry =
        serde_json::from_str(lines[6]).expect("Failed to parse injected message");

    match last_entry {
        SessionEntry::UserMessage { content, timestamp } => {
            assert_eq!(content, "Please continue with the next step.");
            assert!(timestamp.contains("T"));
        }
        other => panic!("Expected UserMessage, got {:?}", other),
    }

    tracing::info!("inject_message test passed");
}

/// Test injecting multiple messages sequentially.
#[test]
fn test_inject_multiple_messages() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let mut content = writer
        .generate_session_file(&timeline, 2, &timeline.session)
        .expect("Failed to generate session");

    // Inject first message
    writer
        .inject_message(&mut content, "First follow-up")
        .expect("Failed to inject first message");

    // Inject second message
    writer
        .inject_message(&mut content, "Second follow-up")
        .expect("Failed to inject second message");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    assert_eq!(lines.len(), 4, "Should have 4 entries total");

    // Verify both injected messages
    let third_entry: SessionEntry = serde_json::from_str(lines[2]).unwrap();
    let fourth_entry: SessionEntry = serde_json::from_str(lines[3]).unwrap();

    match third_entry {
        SessionEntry::UserMessage { content, .. } => {
            assert_eq!(content, "First follow-up");
        }
        other => panic!("Expected UserMessage, got {:?}", other),
    }

    match fourth_entry {
        SessionEntry::UserMessage { content, .. } => {
            assert_eq!(content, "Second follow-up");
        }
        other => panic!("Expected UserMessage, got {:?}", other),
    }
}

/// Test injecting message into empty session.
#[test]
fn test_inject_into_empty_session() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let mut content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    assert!(content.is_empty());

    // Inject into empty session
    writer
        .inject_message(&mut content, "First message in empty session")
        .expect("Should inject into empty session");

    assert!(!content.is_empty());

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    assert_eq!(lines.len(), 1);

    let entry: SessionEntry = serde_json::from_str(lines[0]).unwrap();
    assert!(matches!(entry, SessionEntry::UserMessage { .. }));
}

// ============================================================================
// Tests: Writer Metadata and Configuration
// ============================================================================

/// Test writer returns correct agent type.
#[test]
fn test_writer_agent_type() {
    let writer = MockAgentSessionWriter::new();
    assert_eq!(writer.agent_type(), AgentType::MockAgent);
}

/// Test writer returns correct file extension.
#[test]
fn test_writer_file_extension() {
    let writer = MockAgentSessionWriter::new();
    assert_eq!(writer.file_extension(), "jsonl");
}

/// Test storage pattern returns correct path.
#[test]
fn test_writer_storage_pattern() {
    let writer = MockAgentSessionWriter::new();
    let pattern = writer.storage_pattern(&PathBuf::from("/home/user/project"));

    // Use forward-slash normalization for cross-platform comparison
    let pattern_str = pattern.to_string_lossy().replace('\\', "/");
    assert!(
        pattern_str.ends_with(".mock-agent/sessions"),
        "Storage pattern should end with .mock-agent/sessions, got: {}",
        pattern_str
    );
}

/// Test Default trait implementation.
#[test]
fn test_writer_default() {
    let writer: MockAgentSessionWriter = Default::default();
    assert_eq!(writer.agent_type(), AgentType::MockAgent);
}

/// Test Clone trait implementation.
#[test]
fn test_writer_clone() {
    let writer1 = MockAgentSessionWriter::new();
    let writer2 = writer1.clone();
    assert_eq!(writer1.agent_type(), writer2.agent_type());
}

// ============================================================================
// Tests: JSONL Format Validation
// ============================================================================

/// Test that generated JSONL can be fully round-tripped.
///
/// Generate -> Parse -> Re-serialize -> Compare
#[test]
fn test_jsonl_round_trip() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    // Generate original content
    let original_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let original_str = original_content.as_str().unwrap();

    // Parse all entries
    let entries: Vec<SessionEntry> = original_str
        .lines()
        .map(|line| serde_json::from_str(line).expect("Failed to parse entry"))
        .collect();

    assert_eq!(entries.len(), 6);

    // Re-serialize each entry
    for (i, entry) in entries.iter().enumerate() {
        let json = serde_json::to_string(entry).expect("Failed to re-serialize");
        let reparsed: SessionEntry = serde_json::from_str(&json).expect("Failed to re-parse");

        // Compare key fields based on entry type
        match (&entry, &reparsed) {
            (
                SessionEntry::ToolExecution { tool_name: n1, .. },
                SessionEntry::ToolExecution { tool_name: n2, .. },
            ) => {
                assert_eq!(n1, n2, "Tool name mismatch at entry {}", i);
            }
            (
                SessionEntry::AgentMessage {
                    content: c1,
                    is_thinking: t1,
                    ..
                },
                SessionEntry::AgentMessage {
                    content: c2,
                    is_thinking: t2,
                    ..
                },
            ) => {
                assert_eq!(c1, c2, "Content mismatch at entry {}", i);
                assert_eq!(t1, t2, "is_thinking mismatch at entry {}", i);
            }
            (
                SessionEntry::FileModification { path: p1, .. },
                SessionEntry::FileModification { path: p2, .. },
            ) => {
                assert_eq!(p1, p2, "Path mismatch at entry {}", i);
            }
            (
                SessionEntry::TerminalCommand { command: c1, .. },
                SessionEntry::TerminalCommand { command: c2, .. },
            ) => {
                assert_eq!(c1, c2, "Command mismatch at entry {}", i);
            }
            (
                SessionEntry::UserMessage { content: c1, .. },
                SessionEntry::UserMessage { content: c2, .. },
            ) => {
                assert_eq!(c1, c2, "User message content mismatch at entry {}", i);
            }
            _ => panic!(
                "Entry type mismatch at {}: {:?} vs {:?}",
                i, entry, reparsed
            ),
        }
    }

    tracing::info!("JSONL round-trip test passed for {} entries", entries.len());
}

/// Test that each JSONL line is self-contained (no multi-line entries).
#[test]
fn test_jsonl_single_line_entries() {
    init_tracing();

    let writer = MockAgentSessionWriter::new();
    let timeline = create_comprehensive_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let content_str = content.as_str().unwrap();

    // Each line should be valid JSON on its own
    for (i, line) in content_str.lines().enumerate() {
        let result: Result<serde_json::Value, _> = serde_json::from_str(line);
        assert!(
            result.is_ok(),
            "Line {} is not valid JSON: {}",
            i,
            result.unwrap_err()
        );

        // Verify it's a JSON object (not array or primitive)
        let value = result.unwrap();
        assert!(value.is_object(), "Line {} should be a JSON object", i);

        // Verify it has a "type" field
        assert!(
            value.get("type").is_some(),
            "Line {} should have a 'type' field",
            i
        );
    }
}

// ============================================================================
// Tests: Tool Result Error Handling
// ============================================================================

/// Test session file with tool error results.
#[test]
fn test_tool_error_result_in_session() {
    init_tracing();

    let metadata = SessionMetadata::new("error-test".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

    // Add a tool execution with error result
    timeline.push_event(ObservedEvent::new(
        "evt-error".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "read_file".to_string(),
            args: serde_json::json!({"path": "/nonexistent/file.txt"}),
            result: ToolResult::error("ENOENT: No such file or directory"),
            duration_ms: 5,
        },
        0,
    ));

    let writer = MockAgentSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session with error");

    let content_str = content.as_str().unwrap();
    let entry: SessionEntry = serde_json::from_str(content_str.lines().next().unwrap()).unwrap();

    match entry {
        SessionEntry::ToolExecution { result, .. } => {
            assert!(result.is_error);
            assert!(result.content.contains("ENOENT"));
        }
        other => panic!("Expected ToolExecution, got {:?}", other),
    }
}

// ============================================================================
// Tests: File Modification Types
// ============================================================================

/// Test all file modification types are correctly serialized.
#[test]
fn test_all_file_modification_types() {
    init_tracing();

    let metadata = SessionMetadata::new("file-mod-test".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

    // Add different file modification types
    timeline.push_event(ObservedEvent::new(
        "evt-created".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("new_file.txt"),
            modification_type: FileModificationType::Created,
            bytes_changed: 100,
        },
        0,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-modified".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("existing.txt"),
            modification_type: FileModificationType::Modified,
            bytes_changed: 50,
        },
        100,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-deleted".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("removed.txt"),
            modification_type: FileModificationType::Deleted,
            bytes_changed: 0,
        },
        200,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-renamed".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("new_name.txt"),
            modification_type: FileModificationType::Renamed {
                from: PathBuf::from("old_name.txt"),
            },
            bytes_changed: 0,
        },
        300,
    ));

    let writer = MockAgentSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    let mod_types: Vec<String> = lines
        .iter()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            entry["modification_type"].as_str().unwrap_or("unknown").to_string()
        })
        .collect();

    assert_eq!(mod_types, vec!["created", "modified", "deleted", "renamed"]);
}

// ============================================================================
// Tests: Terminal Command Edge Cases
// ============================================================================

/// Test terminal command with no exit code (killed by signal).
#[test]
fn test_terminal_command_killed_by_signal() {
    init_tracing();

    let metadata = SessionMetadata::new("signal-test".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

    timeline.push_event(ObservedEvent::new(
        "evt-killed".to_string(),
        ObservedEventKind::TerminalCommand {
            command: "sleep".to_string(),
            args: vec!["3600".to_string()],
            exit_code: None, // Killed by signal
            stdout_bytes: 0,
            stderr_bytes: 0,
        },
        0,
    ));

    let writer = MockAgentSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let content_str = content.as_str().unwrap();
    let entry: SessionEntry = serde_json::from_str(content_str.lines().next().unwrap()).unwrap();

    match entry {
        SessionEntry::TerminalCommand { exit_code, .. } => {
            assert_eq!(exit_code, None);
        }
        other => panic!("Expected TerminalCommand, got {:?}", other),
    }
}

/// Test terminal command with non-zero exit code.
#[test]
fn test_terminal_command_failed() {
    init_tracing();

    let metadata = SessionMetadata::new("fail-test".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

    timeline.push_event(ObservedEvent::new(
        "evt-failed".to_string(),
        ObservedEventKind::TerminalCommand {
            command: "false".to_string(),
            args: vec![],
            exit_code: Some(1),
            stdout_bytes: 0,
            stderr_bytes: 0,
        },
        0,
    ));

    let writer = MockAgentSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let content_str = content.as_str().unwrap();
    let entry: SessionEntry = serde_json::from_str(content_str.lines().next().unwrap()).unwrap();

    match entry {
        SessionEntry::TerminalCommand { exit_code, .. } => {
            assert_eq!(exit_code, Some(1));
        }
        other => panic!("Expected TerminalCommand, got {:?}", other),
    }
}

// ============================================================================
// E2E Integration Tests (require mock-agent binary)
// ============================================================================

mod e2e_tests {
    use super::*;
    use acp_client_runs_scenario::local_task_harness::LocalTaskHarnessBuilder;
    use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
    use ci_skip_tracker::{skip, skip_if_path_missing};
    use serial_test::serial;
    use std::time::Duration;

    /// Get the path to test scenarios directory.
    fn scenarios_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("tests")
            .join("scenarios")
    }

    /// E2E test: Generate session file from actual mock-agent execution.
    ///
    /// This test:
    /// 1. Runs mock-agent with tool_terminal scenario
    /// 2. Captures events via LocalTaskHarness
    /// 3. Builds ObservedEventTimeline from captured events
    /// 4. Uses MockAgentSessionWriter to generate session file
    /// 5. Verifies the generated file is valid JSONL
    #[tokio::test]
    #[serial]
    async fn e2e_mock_agent_session_file_generation() -> anyhow::Result<()> {
        if cfg!(windows) {
            skip!("LocalTaskHarness/mock-agent tests not supported on Windows");
        }
        init_tracing();
        tracing::info!("Test: e2e_mock_agent_session_file_generation");

        let temp_dir = TempDir::new()?;
        tracing::info!("Working directory: {}", temp_dir.path().display());

        // Use tool_terminal scenario which has tool_use blocks
        let scenario_path = scenarios_dir().join("e2e").join("tool_terminal.yaml");

        skip_if_path_missing!(&scenario_path, "Scenario file");

        tracing::info!("Using scenario: {}", scenario_path.display());

        // Build the LocalTaskHarness
        let mut harness = LocalTaskHarnessBuilder::new(scenario_path.clone())
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(30))
            .idle_timeout(Duration::from_secs(5))
            .build()
            .await?;

        tracing::info!("Harness created, sending prompt...");

        // Execute the scenario and capture events
        let events = match harness.send_prompt("List the files in the current directory").await {
            Ok(events) => {
                tracing::info!("Captured {} events from mock-agent", events.len());
                events
            }
            Err(e) => {
                let error_msg = e.to_string();
                if error_msg.contains("mock-agent")
                    || error_msg.contains("No such file or directory")
                    || error_msg.contains("not found")
                {
                    tracing::info!(
                        "SKIP: mock-agent not available, skipping E2E test: {}",
                        error_msg
                    );
                    harness.cleanup().await?;
                    return Ok(());
                }
                harness.cleanup().await?;
                return Err(e);
            }
        };

        // ================================================================
        // Build ObservedEventTimeline from captured events
        // ================================================================

        let metadata = SessionMetadata::new(
            "e2e-session-writer-test".to_string(),
            temp_dir.path().to_path_buf(),
        )
        .with_agent_version("mock-agent-1.0")
        .with_model("test-model")
        .with_provider("test");

        let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

        // Convert TestEvents to ObservedEvents
        for (i, event) in events.iter().enumerate() {
            let observed = match event {
                TestEvent::ToolUse {
                    name,
                    args,
                    execution_id,
                    ts,
                } => Some(ObservedEvent::with_timestamps(
                    format!("tool-use-{}", execution_id),
                    ObservedEventKind::ToolExecution {
                        tool_name: name.clone(),
                        args: args.clone(),
                        result: ToolResult::success("pending"),
                        duration_ms: 0,
                    },
                    *ts,
                    None,
                    i as u64 * 100,
                )),
                TestEvent::ToolResult {
                    name,
                    output,
                    execution_id,
                    ts,
                } => Some(ObservedEvent::with_timestamps(
                    format!("tool-result-{}", execution_id),
                    ObservedEventKind::ToolExecution {
                        tool_name: name.clone(),
                        args: serde_json::Value::Null,
                        result: ToolResult::success(output),
                        duration_ms: 0,
                    },
                    *ts,
                    Some(*ts),
                    i as u64 * 100,
                )),
                TestEvent::Text { content, ts } => Some(ObservedEvent::with_timestamps(
                    format!("text-{}", i),
                    ObservedEventKind::AgentMessage {
                        content: content.clone(),
                        is_thinking: false,
                    },
                    *ts,
                    Some(*ts),
                    i as u64 * 100,
                )),
                TestEvent::Thinking { content, ts } => Some(ObservedEvent::with_timestamps(
                    format!("thinking-{}", i),
                    ObservedEventKind::AgentMessage {
                        content: content.clone(),
                        is_thinking: true,
                    },
                    *ts,
                    Some(*ts),
                    i as u64 * 100,
                )),
                _ => None,
            };

            if let Some(obs) = observed {
                timeline.push_event(obs);
            }
        }

        tracing::info!("Built ObservedEventTimeline with {} events", timeline.len());

        // ================================================================
        // Use MockAgentSessionWriter to generate session file
        // ================================================================

        let writer = MockAgentSessionWriter::new();

        // Generate full session file
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file from E2E events");

        // Verify content
        assert!(!content.is_empty(), "Session file should not be empty");
        assert!(content.verify_checksum(), "Checksum should be valid");
        assert_eq!(
            content.mime_type, "application/x-jsonlines",
            "MIME type should be JSONL"
        );

        // Parse and verify structure
        let content_str = content.as_str().expect("Content should be UTF-8");
        let line_count = content_str.lines().count();

        tracing::info!(
            "Generated session file: {} bytes, {} lines",
            content.len(),
            line_count
        );

        // Each line should be valid JSON
        for (i, line) in content_str.lines().enumerate() {
            let parsed: Result<SessionEntry, _> = serde_json::from_str(line);
            assert!(
                parsed.is_ok(),
                "Line {} should be valid SessionEntry: {}",
                i,
                parsed.unwrap_err()
            );
        }

        // ================================================================
        // Test trim_to_event_index with E2E data
        // ================================================================

        if timeline.len() >= 2 {
            // Write full session to temp file
            let session_file = temp_dir.path().join("e2e_session.jsonl");
            std::fs::write(&session_file, &content.bytes)?;

            // Trim to half the events
            let trim_to = timeline.len() / 2;
            let trimmed = writer
                .trim_session_file(&session_file, trim_to, &timeline)
                .expect("Failed to trim E2E session");

            let trimmed_lines = trimmed.as_str().unwrap().lines().count();
            assert_eq!(
                trimmed_lines, trim_to,
                "Trimmed session should have {} events",
                trim_to
            );
            assert!(trimmed.verify_checksum());

            tracing::info!(
                "trim_session_file verified: {} -> {} events",
                timeline.len(),
                trim_to
            );
        }

        // ================================================================
        // Test inject_message with E2E data
        // ================================================================

        let mut content_with_injection = content.clone();
        writer
            .inject_message(&mut content_with_injection, "E2E follow-up prompt")
            .expect("Failed to inject message into E2E session");

        let injected_lines = content_with_injection.as_str().unwrap().lines().count();
        assert_eq!(
            injected_lines,
            line_count + 1,
            "Should have one more line after injection"
        );
        assert!(content_with_injection.verify_checksum());

        // Verify the injected message is a UserMessage
        let last_line = content_with_injection.as_str().unwrap().lines().last().unwrap();
        let last_entry: SessionEntry = serde_json::from_str(last_line).unwrap();
        match last_entry {
            SessionEntry::UserMessage { content, .. } => {
                assert_eq!(content, "E2E follow-up prompt");
            }
            other => panic!("Expected UserMessage, got {:?}", other),
        }

        tracing::info!("inject_message verified with E2E data");

        // Cleanup
        harness.cleanup().await?;

        tracing::info!("E2E mock-agent session file generation test completed successfully");
        tracing::info!("  - Events captured: {}", events.len());
        tracing::info!("  - Timeline events: {}", timeline.len());
        tracing::info!("  - Session file size: {} bytes", content.len());

        Ok(())
    }

    /// E2E test with file write scenario to verify FileModification events.
    #[tokio::test]
    #[serial]
    async fn e2e_session_file_with_file_edits() -> anyhow::Result<()> {
        if cfg!(windows) {
            skip!("LocalTaskHarness/mock-agent tests not supported on Windows");
        }
        init_tracing();
        tracing::info!("Test: e2e_session_file_with_file_edits");

        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("tool_execution_file_write.yaml");

        skip_if_path_missing!(&scenario_path, "Scenario file");

        let mut harness = LocalTaskHarnessBuilder::new(scenario_path)
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(30))
            .idle_timeout(Duration::from_secs(5))
            .build()
            .await?;

        let events = match harness.send_prompt("Create a test file").await {
            Ok(events) => events,
            Err(e) => {
                let error_msg = e.to_string();
                if error_msg.contains("mock-agent") || error_msg.contains("not found") {
                    tracing::info!("SKIP: mock-agent not available: {}", error_msg);
                    harness.cleanup().await?;
                    return Ok(());
                }
                harness.cleanup().await?;
                return Err(e);
            }
        };

        // Build timeline with file edit events
        let metadata = SessionMetadata::new(
            "e2e-file-edit-test".to_string(),
            temp_dir.path().to_path_buf(),
        );

        let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

        for (i, event) in events.iter().enumerate() {
            if let TestEvent::FileEdit { path, ts, .. } = event {
                timeline.push_event(ObservedEvent::with_timestamps(
                    format!("file-edit-{}", i),
                    ObservedEventKind::FileModification {
                        path: PathBuf::from(path),
                        modification_type: FileModificationType::Modified,
                        bytes_changed: 0,
                    },
                    *ts,
                    Some(*ts),
                    i as u64 * 100,
                ));
            }
        }

        let writer = MockAgentSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session with file edits");

        assert!(content.verify_checksum());

        // If we captured file edit events, verify they're in the session
        let content_str = content.as_str().unwrap();
        for line in content_str.lines() {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            if entry["type"] == "file_modification" {
                assert!(
                    entry["path"].is_string(),
                    "FileModification should have path"
                );
                assert!(
                    entry["modification_type"].is_string(),
                    "FileModification should have modification_type"
                );
            }
        }

        harness.cleanup().await?;
        tracing::info!("E2E session file with file edits test completed");
        Ok(())
    }
}
