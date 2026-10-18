// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for Codex Integration (M7)
//!
//! This module provides end-to-end tests verifying Codex integration with Agent Harbor:
//!
//! 1. **e2e_codex_acp_event_capture** - Events captured from codex-acp via ACP protocol
//! 2. **e2e_codex_rollout_hook_event_capture** - Events captured from native Codex via --rollout-hook
//! 3. **e2e_codex_session_resume** - Codex can resume from generated session file
//!
//! # Test Strategy
//!
//! Since Codex binaries (codex-acp or native codex) may not be available in all environments,
//! these tests:
//! - Skip gracefully if the binary is not found
//! - Work with simulated hook invocations where binary not available
//! - Are designed to run with real binaries when available
//!
//! # Integration Modes
//!
//! Codex supports two integration modes with Agent Harbor:
//!
//! 1. **ACP Mode (codex-acp)**: Agent Harbor acts as ACP client with full visibility into
//!    the agent's actions through the ACP protocol. Events are captured in real-time as
//!    the agent executes tool calls.
//!
//! 2. **Native Mode with Hooks**: The native Codex CLI can be configured with
//!    `--rollout-hook` to call an external command after each RolloutItem is written.
//!    This allows event capture without requiring ACP support.
//!
//! # References
//!
//! - Codex hook handler: crates/ah-agents/src/codex_session/hooks.rs
//! - Codex session writer: crates/ah-agents/src/codex_session/session_writer.rs
//! - Codex CLI source: https://github.com/openai/codex

use ah_agents::codex_session::{
    CodexContentBlock, CodexFunctionCallPayload, CodexLocalShellCallPayload, CodexMessagePayload,
    CodexResponseContent, CodexResponseItem, CodexRolloutItem, CodexRolloutLine,
    CodexSessionWriter, CodexShellAction,
    hooks::{
        CodexRolloutHookHandler, function_call_to_observed_event,
        local_shell_call_to_observed_event, message_to_observed_event,
    },
};
use ah_core::{AgentSessionWriter, AgentType, ObservedEventKind};
use std::path::PathBuf;
use tempfile::TempDir;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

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
// Test Data: Simulated Codex Rollout Items
// ============================================================================

/// Generate a session_meta JSON for initializing a Codex session.
///
/// This matches the format that Codex produces at the start of each session.
fn make_session_meta_json(session_id: &str, cwd: &str) -> String {
    serde_json::json!({
        "type": "session_meta",
        "payload": {
            "meta": {
                "id": session_id,
                "timestamp": "2025-01-15T10:30:00.000Z",
                "cwd": cwd,
                "originator": "codex-cli",
                "cli_version": "0.1.0",
                "instructions": null
            },
            "git": {
                "commit_hash": "abc123def456",
                "branch": "feature-branch",
                "repository_url": "https://github.com/user/repo.git"
            }
        }
    })
    .to_string()
}

/// Generate an assistant message JSON.
fn make_assistant_message_json(content: &str) -> String {
    serde_json::json!({
        "type": "message",
        "payload": {
            "role": "assistant",
            "content": [
                {
                    "type": "text",
                    "text": content
                }
            ]
        }
    })
    .to_string()
}

/// Generate a thinking message JSON.
fn make_thinking_message_json(thinking: &str) -> String {
    serde_json::json!({
        "type": "message",
        "payload": {
            "role": "assistant",
            "content": [
                {
                    "type": "thinking",
                    "thinking": thinking
                }
            ]
        }
    })
    .to_string()
}

/// Generate a local_shell_call JSON for a completed command.
fn make_local_shell_call_json(command: &str, output: &str, status: &str) -> String {
    serde_json::json!({
        "type": "local_shell_call",
        "payload": {
            "call_id": format!("call_{}", uuid::Uuid::new_v4().as_simple()),
            "status": status,
            "action": {
                "command": command,
                "cwd": "/home/user/project"
            },
            "output": output
        }
    })
    .to_string()
}

/// Generate a function_call JSON.
fn make_function_call_json(name: &str, arguments: &str) -> String {
    serde_json::json!({
        "type": "function_call",
        "payload": {
            "name": name,
            "arguments": arguments,
            "call_id": format!("call_{}", uuid::Uuid::new_v4().as_simple())
        }
    })
    .to_string()
}

/// Generate a user message JSON.
fn make_user_message_json(content: &str) -> String {
    serde_json::json!({
        "type": "message",
        "payload": {
            "role": "user",
            "content": [
                {
                    "type": "text",
                    "text": content
                }
            ]
        }
    })
    .to_string()
}

// ============================================================================
// Test 1: e2e_codex_acp_event_capture
// ============================================================================

/// E2E test verifying events are captured from codex-acp via ACP protocol (M7).
///
/// This test simulates what would happen when codex-acp is running as an ACP client.
/// In this mode, events are captured through the ACP protocol's tool execution lifecycle.
///
/// # Test Approach
///
/// Since codex-acp binary may not be available, this test:
/// 1. Creates a simulated ObservedEventTimeline representing what codex-acp would produce
/// 2. Uses CodexRolloutHookHandler to process the events (same internal structures)
/// 3. Verifies the timeline structure matches what ACP mode would produce
///
/// # Verification Requirements
///
/// - Timeline is correctly initialized with Codex agent type
/// - Events are captured in the correct order
/// - Tool executions (Bash mapped to LocalShellCall, others to FunctionCall) are recorded
/// - Agent messages are captured
/// - Session metadata is properly initialized
#[test]
fn e2e_codex_acp_event_capture() {
    init_tracing();
    tracing::info!("Test: e2e_codex_acp_event_capture");

    let session_id = "codex-acp-session-001";
    let cwd = "/home/user/project";

    // Create a handler to simulate ACP event processing
    // In ACP mode, events come through the protocol, but the internal representation
    // uses the same structures as hook mode
    let mut handler = CodexRolloutHookHandler::new();

    // Verify handler starts uninitialized
    assert!(
        !handler.is_initialized(),
        "Handler should start uninitialized"
    );
    assert!(
        handler.get_observed_timeline().is_none(),
        "Timeline should be None before initialization"
    );

    // Initialize with session metadata (simulating ACP session start)
    let session_meta_json = make_session_meta_json(session_id, cwd);
    handler
        .handle_rollout_item(&session_meta_json)
        .expect("Should handle session_meta");

    // Verify handler is now initialized
    assert!(
        handler.is_initialized(),
        "Handler should be initialized after session_meta"
    );
    assert_eq!(
        handler.get_session_id(),
        Some(session_id),
        "Session ID should match"
    );

    // Simulate a sequence of tool executions via ACP protocol
    // (represented as rollout items)

    // 1. Assistant message
    let msg1 = make_assistant_message_json(
        "I'll help you build this project. Let me check the files first.",
    );
    handler.handle_rollout_item(&msg1).expect("Should handle assistant message");

    // 2. Shell command execution (Bash tool -> LocalShellCall)
    let shell1 = make_local_shell_call_json(
        "ls -la src/",
        "total 16\n-rw-r--r-- 1 user user 1234 main.rs\n-rw-r--r-- 1 user user 5678 lib.rs",
        "completed",
    );
    handler.handle_rollout_item(&shell1).expect("Should handle shell call");

    // 3. Thinking message
    let thinking =
        make_thinking_message_json("I can see main.rs and lib.rs. Let me read the main file.");
    handler.handle_rollout_item(&thinking).expect("Should handle thinking message");

    // 4. Function call (Read tool)
    let func1 =
        make_function_call_json("read_file", r#"{"path": "/home/user/project/src/main.rs"}"#);
    handler.handle_rollout_item(&func1).expect("Should handle function call");

    // 5. Another assistant message
    let msg2 = make_assistant_message_json("The main.rs file looks good. Let me run the build.");
    handler
        .handle_rollout_item(&msg2)
        .expect("Should handle second assistant message");

    // 6. Another shell command (cargo build)
    let shell2 = make_local_shell_call_json(
        "cargo build --release",
        "   Compiling project v0.1.0\n    Finished release [optimized]",
        "completed",
    );
    handler.handle_rollout_item(&shell2).expect("Should handle second shell call");

    // Verify the captured timeline
    let timeline = handler.get_observed_timeline().expect("Timeline should exist");

    // Verify agent type
    assert_eq!(
        timeline.agent_type,
        AgentType::Codex,
        "Agent type should be Codex"
    );

    // Verify session metadata
    assert_eq!(
        timeline.session.session_id, session_id,
        "Session ID should match"
    );
    assert_eq!(timeline.session.cwd, PathBuf::from(cwd), "CWD should match");
    assert_eq!(
        timeline.session.git_branch,
        Some("feature-branch".to_string()),
        "Git branch should be captured"
    );

    // Verify event count (6 events: 3 messages, 2 shell calls, 1 function call)
    assert_eq!(handler.event_count(), 6, "Should have 6 events captured");
    assert_eq!(timeline.len(), 6, "Timeline should have 6 events");

    // Verify event types in order
    let event_types: Vec<&str> = timeline
        .iter()
        .map(|e| match &e.kind {
            ObservedEventKind::AgentMessage { is_thinking, .. } => {
                if *is_thinking {
                    "thinking"
                } else {
                    "message"
                }
            }
            ObservedEventKind::ToolExecution { tool_name, .. } => {
                if tool_name == "Bash" {
                    "bash"
                } else {
                    "function"
                }
            }
            _ => "other",
        })
        .collect();

    assert_eq!(
        event_types,
        vec!["message", "bash", "thinking", "function", "message", "bash"],
        "Event types should match expected sequence"
    );

    // Verify event IDs are unique and sequential
    let event_ids: Vec<&str> = timeline.iter().map(|e| e.id.as_str()).collect();
    for (i, id) in event_ids.iter().enumerate() {
        assert!(
            id.starts_with("codex-hook-"),
            "Event ID should start with 'codex-hook-'"
        );
        let expected_suffix = format!("{:04}", i);
        assert!(
            id.ends_with(&expected_suffix),
            "Event {} ID should end with {}, got {}",
            i,
            expected_suffix,
            id
        );
    }

    // Verify specific event content
    let first_event = timeline.get_event(0).expect("Should have first event");
    match &first_event.kind {
        ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        } => {
            assert!(!is_thinking, "First event should not be thinking");
            assert!(
                content.contains("help you build"),
                "First message content should match"
            );
        }
        _ => panic!("First event should be AgentMessage"),
    }

    let bash_event = timeline.get_event(1).expect("Should have second event");
    match &bash_event.kind {
        ObservedEventKind::ToolExecution {
            tool_name,
            args,
            result,
            ..
        } => {
            assert_eq!(tool_name, "Bash", "Tool name should be Bash");
            assert_eq!(
                args.get("command").and_then(|v| v.as_str()),
                Some("ls -la src/"),
                "Command should match"
            );
            assert!(!result.is_error, "Result should not be error");
            assert!(
                result.content.contains("main.rs"),
                "Output should contain file listing"
            );
        }
        _ => panic!("Second event should be ToolExecution"),
    }

    tracing::info!(
        "e2e_codex_acp_event_capture: {} events captured successfully",
        handler.event_count()
    );
}

// ============================================================================
// Test 2: e2e_codex_rollout_hook_event_capture
// ============================================================================

/// E2E test verifying events are captured from native Codex via --rollout-hook (M7).
///
/// This test simulates the exact flow of Codex's `--rollout-hook` mechanism where
/// Codex calls an external command with the rollout item JSON as the last argument.
///
/// # Hook Invocation
///
/// When Codex is launched with `--rollout-hook ah,hook,codex-rollout-entry`, it calls:
/// ```bash
/// ah hook codex-rollout-entry '{"type":"session_meta","payload":{...}}'
/// ```
///
/// # Test Approach
///
/// This test directly invokes the hook handler with sample JSON matching the format
/// Codex would emit. This validates the integration without requiring the actual
/// Codex binary.
///
/// # Verification Requirements
///
/// - Hook handler correctly parses session_meta to initialize session
/// - Subsequent rollout items are accumulated into ObservedEventTimeline
/// - Tool executions are correctly converted to ObservedEvents
/// - Event IDs are generated sequentially
/// - in_progress shell calls are ignored (only completed/failed are recorded)
/// - User messages are ignored (only assistant messages are recorded)
#[test]
fn e2e_codex_rollout_hook_event_capture() {
    init_tracing();
    tracing::info!("Test: e2e_codex_rollout_hook_event_capture");

    let session_id = "codex-hook-session-002";
    let cwd = "/workspace/my-project";

    // Create the hook handler (simulating the handler that would run in ah hook command)
    let mut handler = CodexRolloutHookHandler::new();

    // Simulate the sequence of --rollout-hook invocations

    // First invocation: session_meta (always first)
    let meta_json = make_session_meta_json(session_id, cwd);
    handler.handle_rollout_item(&meta_json).expect("Should handle session_meta");

    // Verify initialization
    assert!(
        handler.is_initialized(),
        "Should be initialized after session_meta"
    );
    assert_eq!(
        handler.event_count(),
        0,
        "session_meta doesn't count as event"
    );

    // Second invocation: user message (should be IGNORED)
    let user_msg = make_user_message_json("Please help me refactor this code.");
    handler.handle_rollout_item(&user_msg).expect("Should handle user message");
    assert_eq!(handler.event_count(), 0, "User messages should be ignored");

    // Third invocation: assistant message
    let assistant_msg =
        make_assistant_message_json("I'll help you refactor the code. Let me analyze it first.");
    handler
        .handle_rollout_item(&assistant_msg)
        .expect("Should handle assistant message");
    assert_eq!(
        handler.event_count(),
        1,
        "Should have 1 event after assistant message"
    );

    // Fourth invocation: in_progress shell call (should be IGNORED)
    let in_progress_json = serde_json::json!({
        "type": "local_shell_call",
        "payload": {
            "call_id": "call_in_progress",
            "status": "in_progress",
            "action": {
                "command": "long_running_command"
            },
            "output": null
        }
    })
    .to_string();
    handler
        .handle_rollout_item(&in_progress_json)
        .expect("Should handle in_progress shell call");
    assert_eq!(
        handler.event_count(),
        1,
        "in_progress shell calls should be ignored"
    );

    // Fifth invocation: completed shell call (same command, now completed)
    let completed_shell = make_local_shell_call_json(
        "grep -r 'TODO' src/",
        "src/main.rs:42: // TODO: refactor this function\nsrc/lib.rs:100: // TODO: add error handling",
        "completed",
    );
    handler
        .handle_rollout_item(&completed_shell)
        .expect("Should handle completed shell call");
    assert_eq!(
        handler.event_count(),
        2,
        "Should have 2 events after shell call"
    );

    // Sixth invocation: function call (non-Bash tool)
    let func_call = make_function_call_json(
        "Edit",
        r#"{"file_path": "src/main.rs", "old_string": "// TODO: refactor", "new_string": "// DONE: refactored"}"#,
    );
    handler.handle_rollout_item(&func_call).expect("Should handle function call");
    assert_eq!(
        handler.event_count(),
        3,
        "Should have 3 events after function call"
    );

    // Seventh invocation: failed shell call
    let failed_shell = make_local_shell_call_json(
        "cargo test",
        "error[E0425]: cannot find value `undefined_var`",
        "failed",
    );
    handler
        .handle_rollout_item(&failed_shell)
        .expect("Should handle failed shell call");
    assert_eq!(
        handler.event_count(),
        4,
        "Should have 4 events after failed shell call"
    );

    // Eighth invocation: event_msg (informational, should be ignored)
    let event_msg_json = serde_json::json!({
        "type": "event_msg",
        "payload": {
            "message": "Session checkpoint saved",
            "level": "info"
        }
    })
    .to_string();
    handler.handle_rollout_item(&event_msg_json).expect("Should handle event_msg");
    assert_eq!(handler.event_count(), 4, "event_msg should not be counted");

    // Verify the final timeline
    let timeline = handler.get_observed_timeline().expect("Timeline should exist");

    // Verify structure
    assert_eq!(timeline.agent_type, AgentType::Codex);
    assert_eq!(timeline.session.session_id, session_id);
    assert_eq!(timeline.len(), 4);

    // Verify event types
    let event_types: Vec<&str> = timeline
        .iter()
        .map(|e| match &e.kind {
            ObservedEventKind::AgentMessage { .. } => "message",
            ObservedEventKind::ToolExecution { tool_name, .. } => {
                if tool_name == "Bash" {
                    "bash"
                } else {
                    "function"
                }
            }
            _ => "other",
        })
        .collect();

    assert_eq!(
        event_types,
        vec!["message", "bash", "function", "bash"],
        "Event types should match expected sequence"
    );

    // Verify the failed shell call has is_error = true
    let failed_event = timeline.get_event(3).expect("Should have fourth event");
    match &failed_event.kind {
        ObservedEventKind::ToolExecution { result, .. } => {
            assert!(
                result.is_error,
                "Failed shell call should have is_error = true"
            );
            assert!(
                result.content.contains("E0425"),
                "Error content should be preserved"
            );
        }
        _ => panic!("Fourth event should be ToolExecution"),
    }

    // Test that we can take the timeline (simulating end of session)
    let taken_timeline = handler.take_observed_timeline();
    assert!(taken_timeline.is_some(), "Should be able to take timeline");
    assert!(
        handler.get_observed_timeline().is_none(),
        "Timeline should be None after take"
    );

    tracing::info!(
        "e2e_codex_rollout_hook_event_capture: {} events captured, filtering verified",
        taken_timeline.unwrap().len()
    );
}

// ============================================================================
// Test 3: e2e_codex_session_resume
// ============================================================================

/// E2E test verifying Codex can resume from a generated session file (M7).
///
/// This test validates the complete workflow:
/// 1. Capture events via hook handler
/// 2. Generate a session file using CodexSessionWriter
/// 3. Verify the generated file has the format Codex reads on resume
/// 4. Validate the thread id `codex resume` would take
///
/// # Session File Format
///
/// Codex session files are JSONL files stored under the thread UUID at:
/// ```text
/// $CODEX_HOME/sessions/YYYY/MM/DD/rollout-YYYY-MM-DDThh-mm-ss-<uuid>.jsonl
/// ```
///
/// The first line is always a session_meta header with the thread fields
/// flat under `payload` (`payload.id` is the thread UUID), followed by
/// `response_item` and `event_msg` lines. A captured session ID that is not
/// a UUID is replaced by a fresh UUID, which the writer reports as the
/// content's native session ID.
///
/// # Resume Capability
///
/// Codex resumes a thread by its UUID:
/// ```bash
/// codex resume <uuid>
/// ```
///
/// # Test Approach
///
/// This test generates a session file from captured events and validates:
/// - The file structure matches Codex's expected format
/// - A user message can be injected for resume prompt
/// - The trim_session_file operation works correctly for partial replay
#[test]
fn e2e_codex_session_resume() {
    init_tracing();
    tracing::info!("Test: e2e_codex_session_resume");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_id = "codex-resume-session-003";
    let cwd = "/home/user/resume-project";

    // Phase 1: Capture events via hook handler
    let mut handler = CodexRolloutHookHandler::new();

    // Initialize session
    handler
        .handle_rollout_item(&make_session_meta_json(session_id, cwd))
        .expect("Should handle session_meta");

    // Add some events to the session
    handler
        .handle_rollout_item(&make_assistant_message_json(
            "I'll implement the feature you requested.",
        ))
        .expect("Should handle message");

    handler
        .handle_rollout_item(&make_local_shell_call_json(
            "git status",
            "On branch feature-impl\nnothing to commit, working tree clean",
            "completed",
        ))
        .expect("Should handle shell call");

    handler
        .handle_rollout_item(&make_function_call_json(
            "Write",
            r#"{"file_path": "src/feature.rs", "content": "pub fn new_feature() {\n    // Implementation\n}"}"#,
        ))
        .expect("Should handle function call");

    handler
        .handle_rollout_item(&make_assistant_message_json(
            "I've created the initial implementation. Let me run the tests.",
        ))
        .expect("Should handle second message");

    handler
        .handle_rollout_item(&make_local_shell_call_json(
            "cargo test",
            "test result: FAILED. 1 passed; 1 failed",
            "failed",
        ))
        .expect("Should handle failed test");

    // Verify we have events
    assert_eq!(handler.event_count(), 5, "Should have 5 events");

    // Phase 2: Generate session file using CodexSessionWriter
    let timeline = handler.get_observed_timeline().expect("Timeline should exist");

    let writer = CodexSessionWriter::new("0.1.0".to_string());

    // Generate full session file
    let content = writer
        .generate_session_file(timeline, timeline.len(), &timeline.session)
        .expect("Should generate session file");

    // Verify MIME type
    assert_eq!(
        content.mime_type, "application/x-jsonlines",
        "MIME type should be application/x-jsonlines"
    );

    // Verify checksum is valid
    assert!(content.verify_checksum(), "Checksum should be valid");

    // Phase 3: Verify the generated file structure
    let content_str = content.as_str().expect("Content should be valid UTF-8");
    let lines: Vec<&str> = content_str.lines().collect();

    // Should have: 1 header + 2 lines for each of the 5 events = 11 lines.
    // Each assistant message is a response_item message + an agent_message
    // event; each tool call (the shell calls are Bash tool calls) is a
    // function_call + its function_call_output.
    assert_eq!(
        lines.len(),
        1 + 2 * 5,
        "Should have header + 2 lines per event, got {} lines",
        lines.len()
    );

    // Verify first line is session_meta, with the thread fields flat under
    // `payload`
    let raw_header: serde_json::Value =
        serde_json::from_str(lines[0]).expect("First line should be valid JSON");
    assert_eq!(raw_header["type"], "session_meta");
    assert!(
        raw_header["payload"].get("meta").is_none(),
        "The thread fields must not be nested under payload.meta"
    );
    assert_eq!(raw_header["payload"]["source"], "cli");

    let first_line: CodexRolloutLine =
        serde_json::from_str(lines[0]).expect("First line should be valid JSONL");

    let thread_id = match &first_line.item {
        CodexRolloutItem::SessionMeta { payload } => {
            // The captured session ID is not a UUID, so the rollout is stored
            // under a fresh thread UUID, the one `codex resume` takes and the
            // content reports.
            uuid::Uuid::parse_str(&payload.meta.id).expect("The thread id should be a UUID");
            assert_ne!(
                payload.meta.id, session_id,
                "A non-UUID session ID is replaced"
            );
            assert_eq!(
                content.native_session_id.as_deref(),
                Some(payload.meta.id.as_str()),
                "The content reports the thread id its header records"
            );
            assert_eq!(raw_header["payload"]["id"], payload.meta.id.as_str());
            assert_eq!(payload.meta.cwd, cwd, "CWD should match");
            assert_eq!(
                payload.meta.originator, "codex-cli",
                "Originator should be codex-cli"
            );
            payload.meta.id.clone()
        }
        _ => panic!("First line should be SessionMeta"),
    };

    // Verify all lines are valid JSONL
    let parsed_lines: Vec<CodexRolloutLine> = lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("Line {} should be valid JSONL: {}", i, e))
        })
        .collect();
    for (i, parsed) in parsed_lines.iter().enumerate() {
        // Verify timestamp format
        assert!(
            parsed.timestamp.contains('T') && parsed.timestamp.ends_with('Z'),
            "Line {} timestamp should be ISO 8601: {}",
            i,
            parsed.timestamp
        );
    }

    // Verify the body: the captured events in the shapes Codex reads
    let assert_assistant_turn = |index: usize, text: &str| {
        match &parsed_lines[index].item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::Message { role, content },
            } => {
                assert_eq!(role, "assistant", "Line {} role", index);
                assert_eq!(
                    content,
                    &vec![CodexResponseContent::OutputText {
                        text: text.to_string()
                    }],
                    "Line {} content",
                    index
                );
            }
            other => panic!(
                "Line {} should be an assistant message, got {:?}",
                index, other
            ),
        }
        match &parsed_lines[index + 1].item {
            CodexRolloutItem::EventMsg { payload } => {
                assert_eq!(payload.kind.as_deref(), Some("agent_message"));
                assert_eq!(payload.message.as_deref(), Some(text));
            }
            other => panic!(
                "Line {} should be an agent_message event, got {:?}",
                index + 1,
                other
            ),
        }
    };
    let assert_tool_call = |index: usize, tool: &str| -> (serde_json::Value, String) {
        let (arguments, call_id) = match &parsed_lines[index].item {
            CodexRolloutItem::ResponseItem {
                payload:
                    CodexResponseItem::FunctionCall {
                        name,
                        arguments,
                        call_id,
                    },
            } => {
                assert_eq!(name, tool, "Line {} tool name", index);
                (arguments, call_id)
            }
            other => panic!("Line {} should be a function_call, got {:?}", index, other),
        };
        let arguments: serde_json::Value =
            serde_json::from_str(arguments).expect("arguments should be a JSON string");
        match &parsed_lines[index + 1].item {
            CodexRolloutItem::ResponseItem {
                payload:
                    CodexResponseItem::FunctionCallOutput {
                        call_id: output_call_id,
                        output,
                    },
            } => {
                assert_eq!(
                    output_call_id,
                    call_id,
                    "Line {} output must answer the call before it",
                    index + 1
                );
                (arguments, output.clone())
            }
            other => panic!(
                "Line {} should be a function_call_output, got {:?}",
                index + 1,
                other
            ),
        }
    };
    assert_assistant_turn(1, "I'll implement the feature you requested.");
    let (git_args, git_output) = assert_tool_call(3, "Bash");
    assert_eq!(git_args["command"], "git status");
    assert_eq!(
        git_output,
        "On branch feature-impl\nnothing to commit, working tree clean"
    );
    let (write_args, write_output) = assert_tool_call(5, "Write");
    assert_eq!(write_args["file_path"], "src/feature.rs");
    assert_eq!(
        write_output, "",
        "The hook records no output for a function_call"
    );
    assert_assistant_turn(
        7,
        "I've created the initial implementation. Let me run the tests.",
    );
    let (test_args, test_output) = assert_tool_call(9, "Bash");
    assert_eq!(test_args["command"], "cargo test");
    assert_eq!(
        test_output, "test result: FAILED. 1 passed; 1 failed",
        "The failed command's output is preserved"
    );

    // Phase 4: Test user message injection for resume
    let mut mutable_content = content.clone();
    let resume_prompt = "Please continue and fix the failing test.";

    writer
        .inject_message(&mut mutable_content, resume_prompt)
        .expect("Should inject resume message");

    // Verify content grew
    assert!(
        mutable_content.len() > content.len(),
        "Content should grow after injection"
    );

    // Verify checksum was updated and is valid
    assert!(
        mutable_content.verify_checksum(),
        "Updated checksum should be valid"
    );

    // Verify the injected message is at the end
    let updated_str = mutable_content.as_str().expect("Updated content should be valid UTF-8");
    let updated_lines: Vec<&str> = updated_str.lines().collect();

    assert_eq!(
        updated_lines.len(),
        lines.len() + 2,
        "Should have the two lines of a user turn more after injection"
    );
    assert_eq!(
        mutable_content.native_session_id.as_deref(),
        Some(thread_id.as_str()),
        "Injection does not change the thread"
    );

    let message_line: CodexRolloutLine = serde_json::from_str(updated_lines[lines.len()])
        .expect("Injected message line should be valid");
    match &message_line.item {
        CodexRolloutItem::ResponseItem {
            payload: CodexResponseItem::Message { role, content },
        } => {
            assert_eq!(role, "user", "Injected message should be user role");
            assert_eq!(
                content,
                &vec![CodexResponseContent::InputText {
                    text: resume_prompt.to_string()
                }],
                "Injected message should be one input_text part with the prompt"
            );
        }
        other => panic!("Injected line should be a user message, got {:?}", other),
    }

    let event_line: CodexRolloutLine =
        serde_json::from_str(updated_lines.last().unwrap()).expect("Last line should be valid");
    match &event_line.item {
        CodexRolloutItem::EventMsg { payload } => {
            assert_eq!(payload.kind.as_deref(), Some("user_message"));
            assert_eq!(payload.message.as_deref(), Some(resume_prompt));
        }
        other => panic!("Last line should be a user_message event, got {:?}", other),
    }

    // Phase 5: Test session trimming for partial replay
    let session_file = temp_dir.path().join("session.rollout.jsonl");
    std::fs::write(&session_file, &content.bytes).expect("Should write session file");

    // Trim to the header + the first 3 lines after it (4 lines)
    let trimmed = writer
        .trim_session_file(&session_file, 3, timeline)
        .expect("Should trim session file");

    let trimmed_str = trimmed.as_str().expect("Trimmed content should be valid UTF-8");
    let trimmed_lines: Vec<&str> = trimmed_str.lines().collect();

    assert_eq!(
        trimmed_lines.len(),
        4,
        "Trimmed should have header + 3 lines = 4 lines"
    );

    // The kept lines are the original ones, verbatim, and the trimmed
    // content reports the header's thread id.
    for (i, line) in trimmed_lines.iter().enumerate() {
        let kept: serde_json::Value = serde_json::from_str(line).expect("JSON");
        let original: serde_json::Value = serde_json::from_str(lines[i]).expect("JSON");
        assert_eq!(kept, original, "Trimmed line {} should be kept verbatim", i);
    }
    assert_eq!(
        trimmed.native_session_id.as_deref(),
        Some(thread_id.as_str()),
        "The trimmed content reports the header's thread id"
    );

    // Verify trimmed file still has valid structure
    for (i, line) in trimmed_lines.iter().enumerate() {
        let _: CodexRolloutLine = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("Trimmed line {} should be valid: {}", i, e));
    }

    // Verify checksum is valid
    assert!(
        trimmed.verify_checksum(),
        "Trimmed checksum should be valid"
    );

    // Phase 6: Verify file extension and storage pattern
    assert_eq!(
        writer.file_extension(),
        "rollout.jsonl",
        "File extension should be rollout.jsonl"
    );

    let storage_pattern = writer.storage_pattern(std::path::Path::new(cwd));
    // Use forward-slash normalization for cross-platform comparison
    assert!(
        storage_pattern.to_string_lossy().replace('\\', "/").contains(".codex/sessions"),
        "Storage pattern should contain .codex/sessions"
    );

    tracing::info!(
        "e2e_codex_session_resume: Generated {} bytes, {} lines, trimmed to {} lines",
        content.len(),
        lines.len(),
        trimmed_lines.len()
    );
}

// ============================================================================
// Additional Helper Tests
// ============================================================================

/// Test that conversion functions produce correct ObservedEvents.
#[test]
fn e2e_codex_conversion_functions() {
    init_tracing();
    tracing::info!("Test: e2e_codex_conversion_functions");

    // Test local_shell_call_to_observed_event
    let shell_payload = CodexLocalShellCallPayload {
        call_id: "call_test123".to_string(),
        status: "completed".to_string(),
        action: CodexShellAction {
            command: "echo 'hello'".to_string(),
            cwd: Some("/tmp".to_string()),
        },
        output: Some("hello".to_string()),
    };

    let shell_event = local_shell_call_to_observed_event(&shell_payload, 5);
    assert_eq!(shell_event.id, "codex-hook-0005");
    match &shell_event.kind {
        ObservedEventKind::ToolExecution {
            tool_name,
            args,
            result,
            ..
        } => {
            assert_eq!(tool_name, "Bash");
            assert_eq!(args["command"], "echo 'hello'");
            assert_eq!(args["cwd"], "/tmp");
            assert!(!result.is_error);
            assert_eq!(result.content, "hello");
        }
        _ => panic!("Expected ToolExecution"),
    }

    // Test function_call_to_observed_event
    let func_payload = CodexFunctionCallPayload {
        name: "Read".to_string(),
        arguments: r#"{"file_path": "/test.txt"}"#.to_string(),
        call_id: "call_func456".to_string(),
    };

    let func_event = function_call_to_observed_event(&func_payload, 10);
    assert_eq!(func_event.id, "codex-hook-0010");
    match &func_event.kind {
        ObservedEventKind::ToolExecution {
            tool_name, args, ..
        } => {
            assert_eq!(tool_name, "Read");
            assert_eq!(args["file_path"], "/test.txt");
        }
        _ => panic!("Expected ToolExecution"),
    }

    // Test message_to_observed_event with text
    let text_payload = CodexMessagePayload {
        role: "assistant".to_string(),
        content: vec![CodexContentBlock::Text {
            text: "Hello, I'm here to help.".to_string(),
        }],
    };

    let text_event = message_to_observed_event(&text_payload, 0);
    match &text_event.kind {
        ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        } => {
            assert!(!is_thinking);
            assert_eq!(content, "Hello, I'm here to help.");
        }
        _ => panic!("Expected AgentMessage"),
    }

    // Test message_to_observed_event with thinking
    let thinking_payload = CodexMessagePayload {
        role: "assistant".to_string(),
        content: vec![CodexContentBlock::Thinking {
            thinking: "Let me analyze this...".to_string(),
        }],
    };

    let thinking_event = message_to_observed_event(&thinking_payload, 1);
    match &thinking_event.kind {
        ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        } => {
            assert!(is_thinking);
            assert_eq!(content, "Let me analyze this...");
        }
        _ => panic!("Expected AgentMessage"),
    }

    tracing::info!("e2e_codex_conversion_functions: All conversions validated");
}

/// Test handler with explicit session configuration.
#[test]
fn e2e_codex_handler_with_session() {
    init_tracing();
    tracing::info!("Test: e2e_codex_handler_with_session");

    // Create handler with explicit session (useful for testing or pre-initialization)
    let handler = CodexRolloutHookHandler::with_session(
        "pre-configured-session".to_string(),
        PathBuf::from("/pre-configured/path"),
    );

    assert!(
        handler.is_initialized(),
        "Should be initialized immediately"
    );
    assert_eq!(
        handler.get_session_id(),
        Some("pre-configured-session"),
        "Session ID should match"
    );
    assert_eq!(
        handler.get_cwd(),
        Some(&PathBuf::from("/pre-configured/path")),
        "CWD should match"
    );

    let timeline = handler.get_observed_timeline().expect("Timeline should exist");
    assert_eq!(timeline.agent_type, AgentType::Codex);
    assert_eq!(timeline.session.session_id, "pre-configured-session");

    tracing::info!("e2e_codex_handler_with_session: Pre-configuration validated");
}

/// Test error handling for processing events before session initialization.
#[test]
fn e2e_codex_uninitialized_handler_error() {
    init_tracing();
    tracing::info!("Test: e2e_codex_uninitialized_handler_error");

    let mut handler = CodexRolloutHookHandler::new();

    // Try to process a message before session_meta
    let result = handler.handle_rollout_item(&make_assistant_message_json("Hello"));

    assert!(
        result.is_err(),
        "Should error when processing event before session_meta"
    );

    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("Session not initialized"),
        "Error should mention session not initialized"
    );

    tracing::info!("e2e_codex_uninitialized_handler_error: Error handling validated");
}

/// Test full session lifecycle including multiple sessions.
#[test]
fn e2e_codex_session_lifecycle() {
    init_tracing();
    tracing::info!("Test: e2e_codex_session_lifecycle");

    let mut handler = CodexRolloutHookHandler::new();

    // First session
    handler
        .handle_rollout_item(&make_session_meta_json("session-1", "/workspace/1"))
        .expect("Should handle first session_meta");

    handler
        .handle_rollout_item(&make_assistant_message_json("Working on session 1"))
        .expect("Should handle message");

    assert_eq!(handler.get_session_id(), Some("session-1"));
    assert_eq!(handler.event_count(), 1);

    // Take the timeline (simulating session end)
    let timeline1 = handler.take_observed_timeline().expect("Should take timeline");
    assert_eq!(timeline1.session.session_id, "session-1");
    assert_eq!(timeline1.len(), 1);

    // Handler should now be in a partially-reset state
    // Note: session_id and cwd are still set, but timeline is gone
    assert!(
        !handler.is_initialized(),
        "Should not be initialized after take"
    );

    // Start a new session
    handler
        .handle_rollout_item(&make_session_meta_json("session-2", "/workspace/2"))
        .expect("Should handle second session_meta");

    handler
        .handle_rollout_item(&make_assistant_message_json("Working on session 2"))
        .expect("Should handle message");
    handler
        .handle_rollout_item(&make_assistant_message_json("Still on session 2"))
        .expect("Should handle message");

    assert_eq!(handler.get_session_id(), Some("session-2"));
    // Note: event_count continues from previous session (this is intentional)
    // The counter tracks events across handler lifetime, not per session

    let timeline2 = handler.get_observed_timeline().expect("Should have timeline");
    assert_eq!(timeline2.session.session_id, "session-2");
    assert_eq!(timeline2.len(), 2);

    tracing::info!("e2e_codex_session_lifecycle: Session lifecycle validated");
}
