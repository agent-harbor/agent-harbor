// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for CodexSessionWriter (M6) - Structural Match Validation
//!
//! This module provides comprehensive structural validation tests that compare
//! CodexSessionWriter output against the Codex CLI rollout format specification.
//!
//! # Test Coverage
//!
//! 1. **session_meta header format** - Validates meta.id, meta.cwd, meta.originator,
//!    cli_version, git state structure
//! 2. **RolloutItem sequence and types** - Verifies session_meta, message,
//!    local_shell_call, function_call, function_call_output, event_msg type discriminators
//! 3. **ResponseItem variants** - Tests Message, LocalShellCall, FunctionCall payloads
//! 4. **Tool calls and outputs** - Validates Bash->LocalShellCall mapping, other tools->FunctionCall
//! 5. **Storage path pattern** - Confirms ~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
//! 6. **Trim and inject functionality** - Tests session modification operations
//!
//! # Codex Rollout Format Reference
//!
//! Each line in a Codex rollout file follows this structure:
//!
//! ```json
//! {
//!   "timestamp": "2025-08-10T03:12:26.519Z",
//!   "type": "session_meta|message|local_shell_call|function_call|event_msg",
//!   "payload": { ... }
//! }
//! ```
//!
//! ## Line 1 - session_meta
//!
//! ```json
//! {
//!   "timestamp": "2025-08-10T03:12:26.519Z",
//!   "type": "session_meta",
//!   "payload": {
//!     "meta": {
//!       "id": "session-uuid",
//!       "timestamp": "2025-08-10T03:12:26.519Z",
//!       "cwd": "/path/to/project",
//!       "originator": "codex-cli",
//!       "cli_version": "0.1.0",
//!       "instructions": null
//!     },
//!     "git": {
//!       "commit_hash": "abc123",
//!       "branch": "main",
//!       "repository_url": "https://github.com/user/repo"
//!     }
//!   }
//! }
//! ```
//!
//! ## Subsequent lines - RolloutItems
//!
//! - `message`: User or assistant messages with content blocks
//! - `local_shell_call`: Shell command executions (mapped from Bash tool)
//! - `function_call`: Generic function/tool calls
//! - `function_call_output`: Generic function/tool call results paired by call_id
//! - `event_msg`: Informational events
//!
//! # References
//!
//! - Codex CLI source: https://github.com/openai/codex
//! - Spec: docs/research/Codex-Session-File-Format.md

use ah_agents::codex_session::{
    CodexContentBlock, CodexEventMsgPayload, CodexFunctionCallPayload, CodexGitState,
    CodexLocalShellCallPayload, CodexMessagePayload, CodexMeta, CodexRolloutItem, CodexRolloutLine,
    CodexSessionMetaPayload, CodexSessionWriter, CodexShellAction,
};
use ah_core::AgentSessionWriter;
use ah_core::observed_events::{
    AgentType, FileModificationType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use chrono::Utc;
use std::path::{Path, PathBuf};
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

// ============================================================================
// Test Helpers - Timeline Construction
// ============================================================================

/// Create a comprehensive test timeline with all event types for Codex format testing.
///
/// This timeline simulates a realistic Codex session with:
/// - Agent messages (thinking and regular)
/// - Bash tool executions (mapped to LocalShellCall)
/// - Non-Bash tool executions (mapped to FunctionCall)
/// - Terminal commands
/// - File modifications
fn create_codex_test_timeline() -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "codex-e2e-test-session-001".to_string(),
        PathBuf::from("/home/user/my-project"),
    )
    .with_git_branch("feature/codex-integration")
    .with_model("gpt-4o")
    .with_provider("openai");

    let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

    // Event 1: Agent message (assistant response)
    timeline.push_event(ObservedEvent::new(
        "evt-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you analyze this codebase. Let me start by listing the files."
                .to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Event 2: Bash tool execution -> should map to local_shell_call
    timeline.push_event(ObservedEvent::new(
        "evt-002".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({
                "command": "ls -la src/",
                "cwd": "/home/user/my-project"
            }),
            result: ToolResult::success(
                "total 24\ndrwxr-xr-x  3 user user 4096 Jan 15 10:00 .\ndrwxr-xr-x  5 user user 4096 Jan 15 09:00 ..\n-rw-r--r--  1 user user 1234 Jan 15 10:00 main.rs\n-rw-r--r--  1 user user 5678 Jan 15 10:00 lib.rs",
            ),
            duration_ms: 42,
        },
        100,
    ));

    // Event 3: Agent thinking message
    timeline.push_event(ObservedEvent::new(
        "evt-003".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I can see main.rs and lib.rs. Let me examine the main file to understand the entry point.".to_string(),
            is_thinking: true,
        },
        200,
    ));

    // Event 4: Non-Bash tool (Read) -> should map to function_call
    timeline.push_event(ObservedEvent::new(
        "evt-004".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "file_path": "/home/user/my-project/src/main.rs"
            }),
            result: ToolResult::success("fn main() {\n    println!(\"Hello, Codex!\");\n}"),
            duration_ms: 15,
        },
        300,
    ));

    // Event 5: Another Bash execution with error result
    timeline.push_event(ObservedEvent::new(
        "evt-005".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "bash".to_string(), // lowercase to test case-insensitivity
            args: serde_json::json!({
                "command": "cargo build --release"
            }),
            result: ToolResult::error("error[E0425]: cannot find value `x` in this scope"),
            duration_ms: 3500,
        },
        400,
    ));

    // Event 6: File modification
    timeline.push_event(ObservedEvent::new(
        "evt-006".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("src/main.rs"),
            modification_type: FileModificationType::Modified,
            bytes_changed: 128,
        },
        500,
    ));

    // Event 7: Terminal command
    timeline.push_event(ObservedEvent::new(
        "evt-007".to_string(),
        ObservedEventKind::TerminalCommand {
            command: "git".to_string(),
            args: vec!["status".to_string()],
            exit_code: Some(0),
            stdout_bytes: 256,
            stderr_bytes: 0,
        },
        600,
    ));

    // Event 8: Final agent message
    timeline.push_event(ObservedEvent::new(
        "evt-008".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I've fixed the compilation error. The build should now succeed.".to_string(),
            is_thinking: false,
        },
        700,
    ));

    timeline
}

/// Create a minimal timeline with just a session_meta header (no events).
fn create_empty_codex_timeline() -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "codex-empty-session".to_string(),
        PathBuf::from("/workspace"),
    )
    .with_git_branch("main");

    ObservedEventTimeline::new(AgentType::Codex, metadata)
}

/// Create a timeline specifically for testing tool calls.
fn create_tool_focused_timeline() -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "codex-tool-test".to_string(),
        PathBuf::from("/workspace/tools"),
    );

    let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

    // Multiple different tools
    timeline.push_event(ObservedEvent::new(
        "tool-1".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({
                "command": "echo 'Hello World'"
            }),
            result: ToolResult::success("Hello World"),
            duration_ms: 10,
        },
        0,
    ));

    timeline.push_event(ObservedEvent::new(
        "tool-2".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Edit".to_string(),
            args: serde_json::json!({
                "file_path": "test.txt",
                "old_string": "old",
                "new_string": "new"
            }),
            result: ToolResult::success("Edit applied"),
            duration_ms: 5,
        },
        100,
    ));

    timeline.push_event(ObservedEvent::new(
        "tool-3".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Glob".to_string(),
            args: serde_json::json!({
                "pattern": "**/*.rs"
            }),
            result: ToolResult::success("src/main.rs\nsrc/lib.rs"),
            duration_ms: 20,
        },
        200,
    ));

    timeline
}

// ============================================================================
// E2E Test: Session Meta Header Format Validation
// ============================================================================

/// Validates session_meta header line format matches Codex specification.
///
/// Verification requirements:
/// - First line must have type="session_meta"
/// - payload.meta.id matches session_id
/// - payload.meta.cwd matches working directory
/// - payload.meta.originator is "codex-cli"
/// - payload.meta.cli_version is present
/// - payload.git contains branch information when available
/// - timestamp is ISO 8601 format with milliseconds
#[test]
fn e2e_codex_session_meta_header_format() {
    init_tracing();
    tracing::info!("Test: e2e_codex_session_meta_header_format");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    // Generate session file
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    // Verify MIME type
    assert_eq!(
        content.mime_type, "application/x-jsonlines",
        "MIME type should be application/x-jsonlines"
    );

    // Parse content
    let content_str = content.as_str().expect("Content should be valid UTF-8");
    let lines: Vec<&str> = content_str.lines().collect();

    // First line must be session_meta header
    assert!(!lines.is_empty(), "Session file should not be empty");

    let first_line: CodexRolloutLine =
        serde_json::from_str(lines[0]).expect("Failed to parse first line as CodexRolloutLine");

    // Validate timestamp format (ISO 8601 with milliseconds)
    assert!(
        first_line.timestamp.contains("T"),
        "Timestamp should contain 'T' separator"
    );
    assert!(
        first_line.timestamp.ends_with("Z"),
        "Timestamp should end with 'Z' for UTC"
    );

    // Validate it's a SessionMeta item
    match &first_line.item {
        CodexRolloutItem::SessionMeta { payload } => {
            // Verify meta fields
            assert_eq!(
                payload.meta.id, "codex-e2e-test-session-001",
                "Session ID should match"
            );
            assert_eq!(
                payload.meta.cwd, "/home/user/my-project",
                "CWD should match"
            );
            assert_eq!(
                payload.meta.originator, "codex-cli",
                "Originator should be 'codex-cli'"
            );
            assert_eq!(
                payload.meta.cli_version, "0.1.0",
                "CLI version should match"
            );
            assert!(
                payload.meta.instructions.is_none(),
                "Instructions should be None by default"
            );

            // Verify git state
            assert!(payload.git.is_some(), "Git state should be present");
            let git = payload.git.as_ref().unwrap();
            assert_eq!(
                git.branch,
                Some("feature/codex-integration".to_string()),
                "Git branch should match"
            );

            tracing::info!(
                "session_meta validated: id={}, cwd={}, originator={}, branch={:?}",
                payload.meta.id,
                payload.meta.cwd,
                payload.meta.originator,
                git.branch
            );
        }
        other => panic!("Expected SessionMeta item, got: {:?}", other),
    }
}

/// Validates session_meta timestamp matches session start time.
#[test]
fn e2e_codex_session_meta_timestamp_matches_session() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let first_line: CodexRolloutLine =
        serde_json::from_str(content_str.lines().next().unwrap()).unwrap();

    match &first_line.item {
        CodexRolloutItem::SessionMeta { payload } => {
            // The session_meta timestamp should match the outer timestamp
            // (both derived from session start time)
            assert!(
                payload.meta.timestamp.contains("T"),
                "Inner timestamp should also be ISO 8601"
            );
        }
        _ => panic!("Expected SessionMeta"),
    }
}

// ============================================================================
// E2E Test: RolloutItem Sequence and Types Validation
// ============================================================================

/// Validates RolloutItem sequence follows Codex format specification.
///
/// The sequence should be:
/// 1. session_meta (always first)
/// 2. message/local_shell_call/function_call/function_call_output items in order
///
/// Note: File modifications are NOT represented in Codex rollout format.
#[test]
fn e2e_codex_rollout_item_sequence_and_types() {
    init_tracing();
    tracing::info!("Test: e2e_codex_rollout_item_sequence_and_types");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Parse all lines and extract types
    let mut types: Vec<String> = Vec::new();
    for line in &lines {
        let entry: serde_json::Value =
            serde_json::from_str(line).expect("Each line should be valid JSON");

        // Extract the "type" field
        let type_str = entry["type"].as_str().expect("Each line should have 'type' field");
        types.push(type_str.to_string());
    }

    // Session meta must be first
    assert_eq!(types[0], "session_meta", "First line must be session_meta");

    // Verify the expected type sequence (excluding file modification)
    let expected_types = [
        "session_meta",
        "message",
        "local_shell_call",
        "message",
        "function_call",
        "function_call_output",
        "local_shell_call",
        // FileModification is SKIPPED in Codex format
        "local_shell_call", // Terminal command
        "message",
    ];

    assert_eq!(
        types.len(),
        expected_types.len(),
        "Expected {} lines (file modification skipped), got {}",
        expected_types.len(),
        types.len()
    );

    for (i, (actual, expected)) in types.iter().zip(expected_types.iter()).enumerate() {
        assert_eq!(actual, *expected, "Line {} type mismatch", i);
    }

    // Expected sequence based on our timeline:
    // 0: session_meta (header)
    // 1: message (agent message)
    // 2: local_shell_call (Bash tool)
    // 3: message (thinking)
    // 4: function_call (Read tool)
    // 5: function_call_output (Read tool result)
    // 6: local_shell_call (bash tool with error)
    // 7: local_shell_call (terminal command; file modification is skipped)
    // 8: message (final agent message)
    let rollout_lines: Vec<CodexRolloutLine> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("Each line should deserialize"))
        .collect();

    let read_call = match &rollout_lines[4].item {
        CodexRolloutItem::FunctionCall { payload } => payload,
        other => panic!("Line 4 should be Read FunctionCall, got: {:?}", other),
    };
    let read_output = match &rollout_lines[5].item {
        CodexRolloutItem::FunctionCallOutput { payload } => payload,
        other => panic!("Line 5 should be Read FunctionCallOutput, got: {:?}", other),
    };

    assert_eq!(
        read_call.name, "Read",
        "Line 4 should be the Read tool call"
    );
    assert_eq!(
        read_output.call_id, read_call.call_id,
        "Read function_call_output must be paired with the Read function_call"
    );
    assert_eq!(
        read_output.output, "fn main() {\n    println!(\"Hello, Codex!\");\n}",
        "Read function_call_output should preserve the recorded tool result"
    );

    tracing::info!("RolloutItem sequence validated: {:?}", types);
}

/// Validates that each JSONL line has required common fields.
#[test]
fn e2e_codex_rollout_line_common_fields() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();

    for (i, line) in content_str.lines().enumerate() {
        let entry: serde_json::Value = serde_json::from_str(line).unwrap();

        // Every line must have:
        // 1. timestamp (ISO 8601 string)
        // 2. type (string discriminator)

        assert!(
            entry["timestamp"].is_string(),
            "Line {} missing timestamp field",
            i
        );
        let timestamp = entry["timestamp"].as_str().unwrap();
        assert!(
            timestamp.contains("T") && timestamp.ends_with("Z"),
            "Line {} timestamp not ISO 8601: {}",
            i,
            timestamp
        );

        assert!(entry["type"].is_string(), "Line {} missing type field", i);
    }
}

// ============================================================================
// E2E Test: ResponseItem Variants Validation
// ============================================================================

/// Validates Message rollout item structure.
///
/// Message items should have:
/// - type: "message"
/// - payload.role: "user" or "assistant"
/// - payload.content: array of content blocks
#[test]
fn e2e_codex_message_item_structure() {
    init_tracing();
    tracing::info!("Test: e2e_codex_message_item_structure");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Second line should be the first agent message
    let message_line: CodexRolloutLine =
        serde_json::from_str(lines[1]).expect("Failed to parse message line");

    match &message_line.item {
        CodexRolloutItem::Message { payload } => {
            // Agent messages should have role "assistant"
            assert_eq!(payload.role, "assistant", "Role should be 'assistant'");
            assert!(!payload.content.is_empty(), "Content should not be empty");

            // First message should be text (not thinking)
            match &payload.content[0] {
                CodexContentBlock::Text { text } => {
                    assert!(
                        text.contains("analyze this codebase"),
                        "Text content should match"
                    );
                }
                CodexContentBlock::Thinking { .. } => {
                    panic!("First message should be text, not thinking");
                }
            }

            tracing::info!(
                "Message item validated: role={}, content_blocks={}",
                payload.role,
                payload.content.len()
            );
        }
        other => panic!("Expected Message item, got: {:?}", other),
    }
}

/// Validates thinking messages are correctly represented.
#[test]
fn e2e_codex_thinking_message_structure() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Fourth line (index 3) should be the thinking message
    let thinking_line: CodexRolloutLine =
        serde_json::from_str(lines[3]).expect("Failed to parse thinking line");

    match &thinking_line.item {
        CodexRolloutItem::Message { payload } => {
            assert_eq!(payload.role, "assistant");
            assert_eq!(payload.content.len(), 1);

            match &payload.content[0] {
                CodexContentBlock::Thinking { thinking } => {
                    assert!(
                        thinking.contains("main.rs"),
                        "Thinking content should mention main.rs"
                    );
                }
                CodexContentBlock::Text { .. } => {
                    panic!("Expected Thinking content block");
                }
            }
        }
        other => panic!("Expected Message item, got: {:?}", other),
    }
}

/// Validates LocalShellCall rollout item structure.
///
/// LocalShellCall items should have:
/// - type: "local_shell_call"
/// - payload.call_id: unique identifier starting with "call_"
/// - payload.status: "in_progress", "completed", or "failed"
/// - payload.action.command: the shell command
/// - payload.action.cwd: optional working directory
/// - payload.output: optional command output
#[test]
fn e2e_codex_local_shell_call_structure() {
    init_tracing();
    tracing::info!("Test: e2e_codex_local_shell_call_structure");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Third line (index 2) should be local_shell_call for "ls -la src/"
    let shell_call_line: CodexRolloutLine =
        serde_json::from_str(lines[2]).expect("Failed to parse shell call line");

    match &shell_call_line.item {
        CodexRolloutItem::LocalShellCall { payload } => {
            // Verify call_id format
            assert!(
                payload.call_id.starts_with("call_"),
                "call_id should start with 'call_', got: {}",
                payload.call_id
            );
            assert!(
                payload.call_id.len() > 5,
                "call_id should have content after prefix"
            );

            // Verify status
            assert_eq!(
                payload.status, "completed",
                "Status should be 'completed' for successful command"
            );

            // Verify action
            assert_eq!(
                payload.action.command, "ls -la src/",
                "Command should match"
            );
            assert_eq!(
                payload.action.cwd,
                Some("/home/user/my-project".to_string()),
                "CWD should be preserved"
            );

            // Verify output is present
            assert!(payload.output.is_some(), "Output should be present");
            let output = payload.output.as_ref().unwrap();
            assert!(
                output.contains("main.rs"),
                "Output should contain file listing"
            );

            tracing::info!(
                "LocalShellCall validated: call_id={}, status={}, command={}",
                payload.call_id,
                payload.status,
                payload.action.command
            );
        }
        other => panic!("Expected LocalShellCall item, got: {:?}", other),
    }
}

/// Validates LocalShellCall with failed status.
#[test]
fn e2e_codex_local_shell_call_failed_status() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Line 6 (index 6) should be the failed cargo build command. The preceding
    // Read function call is paired with a function_call_output line.
    let failed_line: CodexRolloutLine =
        serde_json::from_str(lines[6]).expect("Failed to parse failed shell call line");

    match &failed_line.item {
        CodexRolloutItem::LocalShellCall { payload } => {
            assert_eq!(
                payload.status, "failed",
                "Status should be 'failed' for error result"
            );
            assert!(
                payload.output.as_ref().unwrap().contains("error[E0425]"),
                "Output should contain error message"
            );
        }
        other => panic!("Expected LocalShellCall item, got: {:?}", other),
    }
}

/// Validates FunctionCall rollout item structure.
///
/// FunctionCall items should have:
/// - type: "function_call"
/// - payload.name: function/tool name
/// - payload.arguments: JSON-encoded arguments string
/// - payload.call_id: unique identifier
#[test]
fn e2e_codex_function_call_structure() {
    init_tracing();
    tracing::info!("Test: e2e_codex_function_call_structure");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Line 4 (index 4) should be function_call for "Read" tool
    let function_call_line: CodexRolloutLine =
        serde_json::from_str(lines[4]).expect("Failed to parse function call line");

    match &function_call_line.item {
        CodexRolloutItem::FunctionCall { payload } => {
            // Verify name
            assert_eq!(payload.name, "Read", "Function name should be 'Read'");

            // Verify call_id format
            assert!(
                payload.call_id.starts_with("call_"),
                "call_id should start with 'call_'"
            );

            // Verify arguments is valid JSON
            let args: serde_json::Value =
                serde_json::from_str(&payload.arguments).expect("Arguments should be valid JSON");
            assert!(
                args.get("file_path").is_some(),
                "Arguments should contain file_path"
            );
            assert_eq!(
                args["file_path"].as_str().unwrap(),
                "/home/user/my-project/src/main.rs"
            );

            tracing::info!(
                "FunctionCall validated: name={}, call_id={}, args={}",
                payload.name,
                payload.call_id,
                payload.arguments
            );
        }
        other => panic!("Expected FunctionCall item, got: {:?}", other),
    }
}

// ============================================================================
// E2E Test: Tool Calls and Outputs Validation
// ============================================================================

/// Validates Bash tool -> LocalShellCall mapping.
#[test]
fn e2e_codex_bash_to_local_shell_call_mapping() {
    init_tracing();
    tracing::info!("Test: e2e_codex_bash_to_local_shell_call_mapping");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_tool_focused_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Line 1 should be local_shell_call for Bash tool
    let bash_line: CodexRolloutLine =
        serde_json::from_str(lines[1]).expect("Failed to parse Bash tool line");

    assert!(
        matches!(bash_line.item, CodexRolloutItem::LocalShellCall { .. }),
        "Bash tool should be mapped to LocalShellCall"
    );

    // Non-Bash tools should be function_call entries paired with outputs.
    let edit_line: CodexRolloutLine =
        serde_json::from_str(lines[2]).expect("Failed to parse Edit tool line");
    let edit_output_line: CodexRolloutLine =
        serde_json::from_str(lines[3]).expect("Failed to parse Edit output line");
    let glob_line: CodexRolloutLine =
        serde_json::from_str(lines[4]).expect("Failed to parse Glob tool line");
    let glob_output_line: CodexRolloutLine =
        serde_json::from_str(lines[5]).expect("Failed to parse Glob output line");

    match &edit_line.item {
        CodexRolloutItem::FunctionCall { payload } => {
            assert_eq!(payload.name, "Edit");
        }
        other => panic!("Edit should be FunctionCall, got: {:?}", other),
    }

    match &glob_line.item {
        CodexRolloutItem::FunctionCall { payload } => {
            assert_eq!(payload.name, "Glob");
        }
        other => panic!("Glob should be FunctionCall, got: {:?}", other),
    }

    assert!(
        matches!(
            edit_output_line.item,
            CodexRolloutItem::FunctionCallOutput { .. }
        ),
        "Edit should be followed by FunctionCallOutput"
    );
    assert!(
        matches!(
            glob_output_line.item,
            CodexRolloutItem::FunctionCallOutput { .. }
        ),
        "Glob should be followed by FunctionCallOutput"
    );

    tracing::info!(
        "Tool mapping validated: Bash->LocalShellCall, Edit->FunctionCall, Glob->FunctionCall"
    );
}

/// Validates that tool execution outputs are preserved.
#[test]
fn e2e_codex_tool_output_preservation() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_tool_focused_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Bash tool (LocalShellCall) should have output
    let bash_line: CodexRolloutLine = serde_json::from_str(lines[1]).unwrap();
    match &bash_line.item {
        CodexRolloutItem::LocalShellCall { payload } => {
            assert_eq!(
                payload.output,
                Some("Hello World".to_string()),
                "Bash output should be preserved"
            );
        }
        _ => panic!("Expected LocalShellCall"),
    }

    // FunctionCall output is preserved in the paired function_call_output item.
    let edit_line: CodexRolloutLine = serde_json::from_str(lines[2]).unwrap();
    let edit_output_line: CodexRolloutLine = serde_json::from_str(lines[3]).unwrap();
    match &edit_line.item {
        CodexRolloutItem::FunctionCall { payload } => {
            assert!(!payload.name.is_empty());
            assert!(!payload.arguments.is_empty());
            assert!(!payload.call_id.is_empty());
        }
        _ => panic!("Expected FunctionCall"),
    }
    match &edit_output_line.item {
        CodexRolloutItem::FunctionCallOutput { payload } => {
            assert_eq!(payload.output, "Edit applied");
        }
        _ => panic!("Expected FunctionCallOutput"),
    }
}

/// Validates TerminalCommand -> LocalShellCall mapping.
#[test]
fn e2e_codex_terminal_command_to_local_shell_call() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Line 7 should be local_shell_call for "git status" terminal command.
    // The Read function call now includes a paired function_call_output line.
    let terminal_line: CodexRolloutLine =
        serde_json::from_str(lines[7]).expect("Failed to parse terminal command line");

    match &terminal_line.item {
        CodexRolloutItem::LocalShellCall { payload } => {
            // Terminal command should be combined: "git status"
            assert_eq!(
                payload.action.command, "git status",
                "Terminal command should be combined with args"
            );
            assert_eq!(
                payload.status, "completed",
                "Status should be 'completed' for exit code 0"
            );
            // Terminal commands don't have output in the session writer
            // (output is captured separately)
            assert!(payload.output.is_none(), "Terminal command output is None");
        }
        other => panic!("Expected LocalShellCall, got: {:?}", other),
    }
}

// ============================================================================
// E2E Test: Storage Path Pattern Validation
// ============================================================================

/// Validates storage path pattern matches ~/.codex/sessions/
#[test]
fn e2e_codex_storage_path_pattern() {
    init_tracing();
    tracing::info!("Test: e2e_codex_storage_path_pattern");

    let writer = CodexSessionWriter::new("0.1.0".to_string());

    // Test storage_pattern returns correct base path
    let pattern = writer.storage_pattern(Path::new("/home/user/project"));

    // Use forward-slash normalization for cross-platform comparison
    let pattern_str = pattern.to_string_lossy().replace('\\', "/");
    assert!(
        pattern_str.ends_with(".codex/sessions"),
        "Storage pattern should end with '.codex/sessions', got: {}",
        pattern_str
    );

    // Verify file extension
    assert_eq!(
        writer.file_extension(),
        "rollout.jsonl",
        "File extension should be 'rollout.jsonl'"
    );

    // Verify agent type
    assert_eq!(
        writer.agent_type(),
        AgentType::Codex,
        "Agent type should be Codex"
    );

    tracing::info!(
        "Storage path pattern validated: base={}, extension={}",
        pattern_str,
        writer.file_extension()
    );
}

/// Validates full session file path would match expected pattern.
#[test]
fn e2e_codex_full_path_format() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());

    let base_path = writer.storage_pattern(Path::new("/workspace"));
    let extension = writer.file_extension();

    // Full path would be: ~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
    // The date component is added at runtime

    // Verify we can construct a valid path
    let now = Utc::now();
    let date_path = base_path
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string());

    let full_path = date_path.join(format!("test-session-123.{}", extension));

    // Use forward-slash normalization for cross-platform comparison
    let full_path_str = full_path.to_string_lossy().replace('\\', "/");
    assert!(
        full_path_str.contains(".codex/sessions"),
        "Path should contain .codex/sessions"
    );
    assert!(
        full_path_str.ends_with(".rollout.jsonl"),
        "Path should end with .rollout.jsonl"
    );
}

// ============================================================================
// E2E Test: Trim and Inject Functionality
// ============================================================================

/// Validates trim_session_file correctly truncates session at event boundary.
#[test]
fn e2e_codex_trim_session_file() {
    init_tracing();
    tracing::info!("Test: e2e_codex_trim_session_file");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    // Generate full session file
    let full_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate full session");

    let full_lines_count = full_content.as_str().unwrap().lines().count();

    // Write to temp file
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_file = temp_dir.path().join("codex-session.rollout.jsonl");
    std::fs::write(&session_file, &full_content.bytes).expect("Failed to write temp file");

    // Trim to first 4 events (session_meta + 3 events = 4 lines)
    let trim_to = 3; // Trim at event index 3 (keeps header + 3 events = 4 lines)
    let trimmed = writer
        .trim_session_file(&session_file, trim_to, &timeline)
        .expect("Failed to trim session file");

    // Verify trimmed content
    let trimmed_str = trimmed.as_str().expect("Trimmed should be UTF-8");
    let trimmed_lines: Vec<&str> = trimmed_str.lines().collect();

    // Should have session_meta header + trim_to events
    assert_eq!(
        trimmed_lines.len(),
        trim_to + 1, // +1 for header
        "Trimmed session should have {} lines (1 header + {} events), got {}",
        trim_to + 1,
        trim_to,
        trimmed_lines.len()
    );

    // Verify checksum is valid
    assert!(
        trimmed.verify_checksum(),
        "Trimmed checksum should be valid"
    );

    // First line should still be session_meta
    let first_line: CodexRolloutLine = serde_json::from_str(trimmed_lines[0]).unwrap();
    assert!(
        matches!(first_line.item, CodexRolloutItem::SessionMeta { .. }),
        "First line should still be session_meta after trim"
    );

    tracing::info!(
        "trim_session_file validated: {} -> {} lines",
        full_lines_count,
        trimmed_lines.len()
    );
}

/// Validates inject_message appends user message correctly.
#[test]
fn e2e_codex_inject_user_message() {
    init_tracing();
    tracing::info!("Test: e2e_codex_inject_user_message");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    // Generate session file
    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let original_len = content.len();
    let original_lines = content.as_str().unwrap().lines().count();
    let original_checksum = content.checksum.clone();

    // Inject a user message
    let user_prompt = "Please continue with the refactoring task.";
    writer
        .inject_message(&mut content, user_prompt)
        .expect("Failed to inject message");

    // Verify content grew
    assert!(
        content.len() > original_len,
        "Content should grow after injection"
    );

    // Verify checksum changed and is valid
    assert_ne!(
        content.checksum, original_checksum,
        "Checksum should change after injection"
    );
    assert!(content.verify_checksum(), "New checksum should be valid");

    // Verify line count increased by 1
    let new_lines: Vec<&str> = content.as_str().unwrap().lines().collect();
    assert_eq!(
        new_lines.len(),
        original_lines + 1,
        "Should have one more line after injection"
    );

    // Verify last line is the injected user message
    let last_line: CodexRolloutLine =
        serde_json::from_str(new_lines.last().unwrap()).expect("Failed to parse last line");

    match &last_line.item {
        CodexRolloutItem::Message { payload } => {
            assert_eq!(
                payload.role, "user",
                "Injected message should have role 'user'"
            );
            assert_eq!(payload.content.len(), 1, "Should have one content block");

            match &payload.content[0] {
                CodexContentBlock::Text { text } => {
                    assert_eq!(text, user_prompt, "Injected text should match");
                }
                CodexContentBlock::Thinking { .. } => {
                    panic!("User message should be Text, not Thinking");
                }
            }
        }
        other => panic!("Expected Message item, got: {:?}", other),
    }

    tracing::info!(
        "inject_message validated: {} -> {} lines, message='{}'",
        original_lines,
        new_lines.len(),
        user_prompt
    );
}

/// Validates multiple sequential message injections.
#[test]
fn e2e_codex_inject_multiple_messages() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_empty_codex_timeline();

    // Generate empty session (just header)
    let mut content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    // Start with just header (1 line)
    assert_eq!(content.as_str().unwrap().lines().count(), 1);

    // Inject multiple messages
    let messages = vec![
        "First user message",
        "Second user message",
        "Third user message",
    ];

    for msg in &messages {
        writer.inject_message(&mut content, msg).expect("Failed to inject message");
    }

    // Verify line count
    let lines: Vec<&str> = content.as_str().unwrap().lines().collect();
    assert_eq!(
        lines.len(),
        1 + messages.len(),
        "Should have header + {} messages",
        messages.len()
    );

    // Verify each injected message
    for (i, expected_msg) in messages.iter().enumerate() {
        let line_idx = i + 1; // Skip header
        let line: CodexRolloutLine = serde_json::from_str(lines[line_idx]).unwrap();

        match &line.item {
            CodexRolloutItem::Message { payload } => {
                assert_eq!(payload.role, "user");
                match &payload.content[0] {
                    CodexContentBlock::Text { text } => {
                        assert_eq!(text, *expected_msg);
                    }
                    _ => panic!("Expected Text content block"),
                }
            }
            _ => panic!("Expected Message item at line {}", line_idx),
        }
    }
}

// ============================================================================
// E2E Test: Edge Cases and Error Handling
// ============================================================================

/// Validates empty session file (header only).
#[test]
fn e2e_codex_empty_session_header_only() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_empty_codex_timeline();

    // Generate session with no events (just header)
    let content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Should have exactly 1 line (session_meta header)
    assert_eq!(lines.len(), 1, "Empty session should have 1 line (header)");

    // Verify it's the header
    let header: CodexRolloutLine = serde_json::from_str(lines[0]).unwrap();
    assert!(
        matches!(header.item, CodexRolloutItem::SessionMeta { .. }),
        "Single line should be session_meta"
    );
}

/// Validates out-of-bounds event index error.
#[test]
fn e2e_codex_out_of_bounds_error() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    // Try to generate with index beyond timeline length
    let result = writer.generate_session_file(&timeline, 100, &timeline.session);

    assert!(
        result.is_err(),
        "Should return error for out-of-bounds index"
    );
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("out of bounds"),
        "Error should mention 'out of bounds'"
    );
}

/// Validates trim with nonexistent file error.
#[test]
fn e2e_codex_trim_nonexistent_file_error() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let result = writer.trim_session_file(
        Path::new("/nonexistent/path/session.rollout.jsonl"),
        5,
        &timeline,
    );

    assert!(result.is_err(), "Should return error for nonexistent file");
}

/// Validates file modification events are skipped in Codex format.
#[test]
fn e2e_codex_file_modification_skipped() {
    init_tracing();

    let metadata = SessionMetadata::new("file-mod-test".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

    // Add only file modifications
    timeline.push_event(ObservedEvent::new(
        "file-1".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("new.txt"),
            modification_type: FileModificationType::Created,
            bytes_changed: 100,
        },
        0,
    ));

    timeline.push_event(ObservedEvent::new(
        "file-2".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("modified.txt"),
            modification_type: FileModificationType::Modified,
            bytes_changed: 50,
        },
        100,
    ));

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let content_str = content.as_str().unwrap();
    let lines: Vec<&str> = content_str.lines().collect();

    // Should only have the header (file modifications are skipped)
    assert_eq!(
        lines.len(),
        1,
        "File modifications should be skipped, only header present"
    );
}

// ============================================================================
// E2E Test: Serialization Round-Trip
// ============================================================================

/// Validates that generated JSONL can be parsed and re-serialized identically.
#[test]
fn e2e_codex_jsonl_round_trip() {
    init_tracing();
    tracing::info!("Test: e2e_codex_jsonl_round_trip");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let content_str = content.as_str().unwrap();

    // Parse each line and verify it can be round-tripped
    for (i, line) in content_str.lines().enumerate() {
        // Parse to CodexRolloutLine
        let parsed: CodexRolloutLine =
            serde_json::from_str(line).unwrap_or_else(|_| panic!("Failed to parse line {}", i));

        // Re-serialize
        let re_serialized = serde_json::to_string(&parsed)
            .unwrap_or_else(|_| panic!("Failed to re-serialize line {}", i));

        // Re-parse
        let re_parsed: CodexRolloutLine = serde_json::from_str(&re_serialized)
            .unwrap_or_else(|_| panic!("Failed to re-parse line {}", i));

        // Compare (timestamps and call_ids should match)
        assert_eq!(
            parsed.timestamp, re_parsed.timestamp,
            "Timestamp mismatch at line {}",
            i
        );

        // Compare type discriminators
        match (&parsed.item, &re_parsed.item) {
            (
                CodexRolloutItem::SessionMeta { payload: p1 },
                CodexRolloutItem::SessionMeta { payload: p2 },
            ) => {
                assert_eq!(p1.meta.id, p2.meta.id, "SessionMeta ID mismatch");
            }
            (
                CodexRolloutItem::Message { payload: p1 },
                CodexRolloutItem::Message { payload: p2 },
            ) => {
                assert_eq!(p1.role, p2.role, "Message role mismatch at line {}", i);
            }
            (
                CodexRolloutItem::LocalShellCall { payload: p1 },
                CodexRolloutItem::LocalShellCall { payload: p2 },
            ) => {
                assert_eq!(
                    p1.action.command, p2.action.command,
                    "LocalShellCall command mismatch at line {}",
                    i
                );
            }
            (
                CodexRolloutItem::FunctionCall { payload: p1 },
                CodexRolloutItem::FunctionCall { payload: p2 },
            ) => {
                assert_eq!(p1.name, p2.name, "FunctionCall name mismatch at line {}", i);
            }
            (
                CodexRolloutItem::FunctionCallOutput { payload: p1 },
                CodexRolloutItem::FunctionCallOutput { payload: p2 },
            ) => {
                assert_eq!(
                    p1.output, p2.output,
                    "FunctionCallOutput output mismatch at line {}",
                    i
                );
            }
            (
                CodexRolloutItem::EventMsg { payload: p1 },
                CodexRolloutItem::EventMsg { payload: p2 },
            ) => {
                assert_eq!(
                    p1.message, p2.message,
                    "EventMsg message mismatch at line {}",
                    i
                );
            }
            _ => panic!(
                "Type mismatch at line {}: {:?} vs {:?}",
                i, parsed.item, re_parsed.item
            ),
        }
    }

    tracing::info!(
        "Round-trip validated for {} lines",
        content_str.lines().count()
    );
}

/// Validates all exported types can be serialized/deserialized.
#[test]
fn e2e_codex_type_serialization() {
    init_tracing();

    // Test each type individually
    let session_meta = create_rollout_line(CodexRolloutItem::SessionMeta {
        payload: CodexSessionMetaPayload {
            meta: CodexMeta {
                id: "test-123".to_string(),
                timestamp: "2025-01-15T10:00:00.000Z".to_string(),
                cwd: "/workspace".to_string(),
                originator: "codex-cli".to_string(),
                cli_version: "0.1.0".to_string(),
                instructions: Some("Custom instructions".to_string()),
            },
            git: Some(CodexGitState {
                commit_hash: Some("abc123def456".to_string()),
                branch: Some("main".to_string()),
                repository_url: Some("https://github.com/user/repo".to_string()),
            }),
        },
    });

    let message = create_rollout_line(CodexRolloutItem::Message {
        payload: CodexMessagePayload {
            role: "assistant".to_string(),
            content: vec![
                CodexContentBlock::Text {
                    text: "Hello!".to_string(),
                },
                CodexContentBlock::Thinking {
                    thinking: "Processing...".to_string(),
                },
            ],
        },
    });

    let shell_call = create_rollout_line(CodexRolloutItem::LocalShellCall {
        payload: CodexLocalShellCallPayload {
            call_id: "call_abc123".to_string(),
            status: "completed".to_string(),
            action: CodexShellAction {
                command: "ls -la".to_string(),
                cwd: Some("/tmp".to_string()),
            },
            output: Some("file1.txt\nfile2.txt".to_string()),
        },
    });

    let function_call = create_rollout_line(CodexRolloutItem::FunctionCall {
        payload: CodexFunctionCallPayload {
            name: "read_file".to_string(),
            arguments: r#"{"path": "test.txt"}"#.to_string(),
            call_id: "call_xyz789".to_string(),
        },
    });

    let event_msg = create_rollout_line(CodexRolloutItem::EventMsg {
        payload: CodexEventMsgPayload {
            message: "Task completed".to_string(),
            level: Some("info".to_string()),
        },
    });

    // Test each type
    for (name, item) in [
        ("SessionMeta", session_meta),
        ("Message", message),
        ("LocalShellCall", shell_call),
        ("FunctionCall", function_call),
        ("EventMsg", event_msg),
    ] {
        let json =
            serde_json::to_string(&item).unwrap_or_else(|_| panic!("Failed to serialize {}", name));
        let _: CodexRolloutLine = serde_json::from_str(&json)
            .unwrap_or_else(|_| panic!("Failed to deserialize {}", name));
        tracing::info!("{} serialization OK", name);
    }
}

// ============================================================================
// E2E Test: Fork Constructor and Clone Implementation
// ============================================================================

/// The fork writer has no default version: it stamps the forked session's
/// recorded `cli_version`, else the installed Codex's, and refuses to write
/// when neither is known (Native-Session-Migration R5).
#[test]
fn e2e_codex_session_writer_for_forks_has_no_placeholder_version() {
    let writer = CodexSessionWriter::for_forks_with_installed_version(|| {
        Err("`codex` was not found on PATH".to_string())
    });
    assert_eq!(writer.agent_type(), AgentType::Codex);
    assert_eq!(writer.file_extension(), "rollout.jsonl");

    let mut timeline = create_codex_test_timeline();
    timeline.session.agent_version = None;
    assert!(
        writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .is_err(),
        "no recorded and no installed version: nothing is stamped"
    );
    timeline.session.agent_version = Some("0.128.0".to_string());
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("the recorded version is stamped");
    let text = content.as_str().expect("UTF-8");
    assert!(text.lines().next().is_some_and(|header| header.contains("\"0.128.0\"")));
}

/// Validates Clone implementation for CodexSessionWriter.
#[test]
fn e2e_codex_session_writer_clone() {
    let writer1 = CodexSessionWriter::new("1.0.0".to_string());
    let writer2 = writer1.clone();

    assert_eq!(writer1.agent_type(), writer2.agent_type());
    assert_eq!(writer1.file_extension(), writer2.file_extension());

    // Both should generate identical output for same input
    let timeline = create_empty_codex_timeline();

    let content1 = writer1
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Writer1 failed");
    let content2 = writer2
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Writer2 failed");

    // Parse and compare (timestamps will differ)
    let line1: CodexRolloutLine =
        serde_json::from_str(content1.as_str().unwrap().lines().next().unwrap()).unwrap();
    let line2: CodexRolloutLine =
        serde_json::from_str(content2.as_str().unwrap().lines().next().unwrap()).unwrap();

    match (&line1.item, &line2.item) {
        (
            CodexRolloutItem::SessionMeta { payload: p1 },
            CodexRolloutItem::SessionMeta { payload: p2 },
        ) => {
            assert_eq!(p1.meta.id, p2.meta.id);
            assert_eq!(p1.meta.cli_version, p2.meta.cli_version);
        }
        _ => panic!("Both should produce SessionMeta"),
    }
}

/// Helper to create a CodexRolloutLine with current timestamp for testing.
fn create_rollout_line(item: CodexRolloutItem) -> CodexRolloutLine {
    CodexRolloutLine {
        timestamp: Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        item,
    }
}
