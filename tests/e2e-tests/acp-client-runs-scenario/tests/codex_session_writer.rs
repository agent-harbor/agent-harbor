// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for CodexSessionWriter (M6) - Structural Match Validation
//!
//! This module provides comprehensive structural validation tests that compare
//! CodexSessionWriter output against the rollout format current Codex CLI
//! (0.162) persists and reads back on `codex resume`.
//!
//! # Test Coverage
//!
//! 1. **session_meta header format** - Validates the flat `payload.id` (thread
//!    UUID), `payload.cwd`, `payload.originator`, `payload.cli_version`,
//!    `payload.source` and git state structure
//! 2. **RolloutItem sequence and types** - Verifies the session_meta,
//!    response_item and event_msg type discriminators (and the `payload.type`
//!    of each), and that the legacy `message`/`local_shell_call`/top-level
//!    `function_call` items are never written
//! 3. **ResponseItem variants** - Tests `message` (user `input_text`,
//!    assistant `output_text`), `function_call` and `function_call_output`
//!    payloads
//! 4. **Tool calls and outputs** - Validates that every tool (Bash included)
//!    and every terminal command maps to a `function_call` paired by `call_id`
//!    with a `function_call_output` carrying its output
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
//!   "type": "session_meta|response_item|event_msg",
//!   "payload": { ... }
//! }
//! ```
//!
//! ## Line 1 - session_meta
//!
//! The thread fields sit directly under `payload` (a legacy header nesting
//! them under `payload.meta` is still readable, but is never written). `id`
//! is the thread UUID `codex resume` takes: the recorded session ID when it
//! is a UUID, else a fresh UUID, which the writer reports as
//! `SessionFileContent::native_session_id`.
//!
//! ```json
//! {
//!   "timestamp": "2025-08-10T03:12:26.519Z",
//!   "type": "session_meta",
//!   "payload": {
//!     "id": "0199f0a0-1111-7222-8333-444455556666",
//!     "timestamp": "2025-08-10T03:12:26.519Z",
//!     "cwd": "/path/to/project",
//!     "originator": "codex-cli",
//!     "cli_version": "0.162.1",
//!     "source": "cli",
//!     "git": {
//!       "commit_hash": "abc123",
//!       "branch": "main",
//!       "repository_url": "https://github.com/user/repo"
//!     }
//!   }
//! }
//! ```
//!
//! ## Subsequent lines
//!
//! - User message: `response_item` `{"type":"message","role":"user",
//!   "content":[{"type":"input_text","text":...}]}` followed by `event_msg`
//!   `{"type":"user_message","message":...}`
//! - Assistant message: `response_item` `{"type":"message","role":"assistant",
//!   "content":[{"type":"output_text","text":...}]}` followed by `event_msg`
//!   `{"type":"agent_message","message":...}`
//! - Thinking: only an `event_msg` `{"type":"agent_reasoning","text":...}`
//! - Tool execution (any tool, Bash included): `response_item`
//!   `{"type":"function_call","name":...,"arguments":"<JSON>","call_id":...}`
//!   followed by `response_item` `{"type":"function_call_output",
//!   "call_id":...,"output":...}`
//! - Terminal command: a `Bash` `function_call` with arguments
//!   `{"command":"<cmd args>"}` and a `function_call_output` whose output is
//!   `exit code N` or `terminated by a signal`
//! - File modifications and session-level events produce no line
//!
//! # References
//!
//! - Codex CLI source: https://github.com/openai/codex
//! - Spec: docs/research/Codex-Session-File-Format.md

use ah_agents::codex_session::{
    CodexContentBlock, CodexEventMsgPayload, CodexFunctionCallPayload, CodexGitState,
    CodexLocalShellCallPayload, CodexMessagePayload, CodexMeta, CodexResponseContent,
    CodexResponseItem, CodexRolloutItem, CodexRolloutLine, CodexSessionMetaPayload,
    CodexSessionWriter, CodexShellAction,
};
use ah_core::observed_events::{
    AgentType, FileModificationType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use ah_core::{AgentSessionWriter, SessionFileContent};
use chrono::Utc;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tracing_subscriber::{EnvFilter, FmtSubscriber};
use uuid::Uuid;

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
/// - Agent messages (regular -> response_item + agent_message event;
///   thinking -> agent_reasoning event)
/// - Bash tool executions (mapped to a `Bash` function_call + output)
/// - Non-Bash tool executions (mapped to a function_call + output)
/// - Terminal commands (mapped to a `Bash` function_call + exit output)
/// - File modifications (not written)
///
/// The recorded session ID is not a UUID, so the generated header carries a
/// fresh thread UUID (see [`assert_fresh_thread_id`]).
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

    // Event 2: Bash tool execution -> `Bash` function_call + function_call_output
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

    // Event 4: Non-Bash tool (Read) -> function_call + function_call_output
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
            tool_name: "bash".to_string(), // lowercase: the name is written as recorded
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
// Test Helpers - Parsing Generated Rollouts
// ============================================================================

/// Line indices of the rollout [`create_codex_test_timeline`] generates.
mod full_timeline_lines {
    pub const HEADER: usize = 0;
    pub const FIRST_MESSAGE: usize = 1;
    pub const FIRST_MESSAGE_EVENT: usize = 2;
    pub const LS_CALL: usize = 3;
    pub const LS_OUTPUT: usize = 4;
    pub const REASONING: usize = 5;
    pub const READ_CALL: usize = 6;
    pub const READ_OUTPUT: usize = 7;
    pub const CARGO_CALL: usize = 8;
    pub const CARGO_OUTPUT: usize = 9;
    // The file modification (event 6) writes no line.
    pub const GIT_CALL: usize = 10;
    pub const GIT_OUTPUT: usize = 11;
    pub const FINAL_MESSAGE: usize = 12;
    pub const FINAL_MESSAGE_EVENT: usize = 13;
    pub const COUNT: usize = 14;
}

/// Every line of `content`, parsed as a [`CodexRolloutLine`].
fn rollout_lines(content: &SessionFileContent) -> Vec<CodexRolloutLine> {
    content
        .as_str()
        .expect("Content should be valid UTF-8")
        .lines()
        .enumerate()
        .map(|(i, line)| {
            serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("Line {} should be a rollout line: {}: {}", i, e, line))
        })
        .collect()
}

/// Every line of `content`, parsed as raw JSON.
fn raw_lines(content: &SessionFileContent) -> Vec<serde_json::Value> {
    content
        .as_str()
        .expect("Content should be valid UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("Each line should be valid JSON"))
        .collect()
}

/// The `function_call` response item in `line`: `(name, arguments parsed as
/// JSON, call_id)`.
fn expect_function_call(line: &CodexRolloutLine) -> (&str, serde_json::Value, &str) {
    match &line.item {
        CodexRolloutItem::ResponseItem {
            payload:
                CodexResponseItem::FunctionCall {
                    name,
                    arguments,
                    call_id,
                },
        } => {
            let args: serde_json::Value = serde_json::from_str(arguments)
                .unwrap_or_else(|e| panic!("arguments should be a JSON string: {e}: {arguments}"));
            (name.as_str(), args, call_id.as_str())
        }
        other => panic!("Expected a function_call response_item, got: {:?}", other),
    }
}

/// The `function_call_output` response item in `line`: `(call_id, output)`.
fn expect_function_call_output(line: &CodexRolloutLine) -> (&str, &str) {
    match &line.item {
        CodexRolloutItem::ResponseItem {
            payload: CodexResponseItem::FunctionCallOutput { call_id, output },
        } => (call_id.as_str(), output.as_str()),
        other => panic!(
            "Expected a function_call_output response_item, got: {:?}",
            other
        ),
    }
}

/// The `message` response item in `line`: `(role, content)`.
fn expect_message(line: &CodexRolloutLine) -> (&str, &[CodexResponseContent]) {
    match &line.item {
        CodexRolloutItem::ResponseItem {
            payload: CodexResponseItem::Message { role, content },
        } => (role.as_str(), content.as_slice()),
        other => panic!("Expected a message response_item, got: {:?}", other),
    }
}

/// The `event_msg` payload in `line`.
fn expect_event(line: &CodexRolloutLine) -> &CodexEventMsgPayload {
    match &line.item {
        CodexRolloutItem::EventMsg { payload } => payload,
        other => panic!("Expected an event_msg, got: {:?}", other),
    }
}

/// Asserts `line` is a tool call paired with its output in `next`: a
/// `call_`-prefixed call_id shared by both. Returns `(name, arguments,
/// output)`.
fn expect_paired_tool_call<'a>(
    line: &'a CodexRolloutLine,
    next: &'a CodexRolloutLine,
) -> (&'a str, serde_json::Value, &'a str) {
    let (name, args, call_id) = expect_function_call(line);
    assert!(
        call_id.starts_with("call_") && call_id.len() > "call_".len(),
        "call_id should be 'call_' followed by an identifier, got: {}",
        call_id
    );
    let (output_call_id, output) = expect_function_call_output(next);
    assert_eq!(
        output_call_id, call_id,
        "function_call_output must answer the function_call before it"
    );
    (name, args, output)
}

/// Asserts the header of a rollout generated for a non-UUID session ID
/// records a fresh thread UUID, the one `content` reports as its native
/// session ID. Returns it.
fn assert_fresh_thread_id(content: &SessionFileContent, recorded_session_id: &str) -> String {
    let lines = rollout_lines(content);
    let id = match &lines[0].item {
        CodexRolloutItem::SessionMeta { payload } => payload.meta.id.clone(),
        other => panic!("Expected SessionMeta first, got: {:?}", other),
    };
    Uuid::parse_str(&id).unwrap_or_else(|e| panic!("thread id should be a UUID: {e}: {id}"));
    assert_ne!(id, recorded_session_id, "a non-UUID session ID is replaced");
    assert_eq!(
        content.native_session_id.as_deref(),
        Some(id.as_str()),
        "the content reports the thread id its header records"
    );
    id
}

/// The legacy item types the writer must never emit.
const LEGACY_LINE_TYPES: [&str; 4] = [
    "message",
    "local_shell_call",
    "function_call",
    "function_call_output",
];

// ============================================================================
// E2E Test: Session Meta Header Format Validation
// ============================================================================

/// Validates session_meta header line format matches what Codex reads.
///
/// Verification requirements:
/// - First line must have type="session_meta"
/// - The thread fields sit directly under `payload` (no `payload.meta`)
/// - payload.id is a thread UUID: the recorded session ID is not one, so it
///   is a fresh UUID, reported as the content's native session ID
/// - payload.cwd matches working directory
/// - payload.originator is "codex-cli"
/// - payload.cli_version is the version the writer was given
/// - payload.source is "cli"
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

    // The raw JSON shape: the thread fields are flat under `payload`.
    let raw: serde_json::Value =
        serde_json::from_str(lines[0]).expect("First line should be valid JSON");
    assert_eq!(raw["type"], "session_meta", "First line type");
    let raw_payload = &raw["payload"];
    assert!(
        raw_payload.get("meta").is_none(),
        "The thread fields must not be nested under payload.meta: {}",
        raw_payload
    );
    for field in [
        "id",
        "timestamp",
        "cwd",
        "originator",
        "cli_version",
        "source",
    ] {
        assert!(
            raw_payload[field].is_string(),
            "payload.{} should be a string: {}",
            field,
            raw_payload
        );
    }
    assert_eq!(
        raw_payload["source"], "cli",
        "payload.source should be 'cli'"
    );
    assert!(
        raw_payload.get("instructions").is_none(),
        "No instructions are written by default: {}",
        raw_payload
    );
    assert_eq!(
        raw_payload["git"]["branch"], "feature/codex-integration",
        "payload.git.branch should match"
    );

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

    // The thread id is a fresh UUID the content reports.
    let thread_id = assert_fresh_thread_id(&content, "codex-e2e-test-session-001");

    // Validate it's a SessionMeta item
    match &first_line.item {
        CodexRolloutItem::SessionMeta { payload } => {
            // Verify meta fields
            assert_eq!(payload.meta.id, thread_id, "Thread ID should match");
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
            assert_eq!(
                payload.meta.source.as_deref(),
                Some("cli"),
                "Source should be 'cli'"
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

/// Validates RolloutItem sequence follows the format Codex reads.
///
/// The sequence should be:
/// 1. session_meta (always first)
/// 2. response_item (message/function_call/function_call_output) and
///    event_msg (agent_message/agent_reasoning) items in event order
///
/// Note: File modifications are NOT represented in Codex rollout format, and
/// the legacy `message`/`local_shell_call`/top-level `function_call` line
/// types are never written.
#[test]
fn e2e_codex_rollout_item_sequence_and_types() {
    use full_timeline_lines as idx;

    init_tracing();
    tracing::info!("Test: e2e_codex_rollout_item_sequence_and_types");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    // Extract each line's (type, payload.type) discriminators
    let types: Vec<(String, Option<String>)> = raw_lines(&content)
        .iter()
        .map(|entry| {
            let type_str = entry["type"].as_str().expect("Each line should have 'type' field");
            let payload_type = entry["payload"]["type"].as_str().map(str::to_string);
            (type_str.to_string(), payload_type)
        })
        .collect();

    // Session meta must be first
    assert_eq!(
        types[idx::HEADER].0,
        "session_meta",
        "First line must be session_meta"
    );

    // Verify the expected type sequence (excluding file modification)
    let expected_types: [(&str, Option<&str>); idx::COUNT] = [
        ("session_meta", None),
        ("response_item", Some("message")), // agent message
        ("event_msg", Some("agent_message")),
        ("response_item", Some("function_call")), // Bash tool
        ("response_item", Some("function_call_output")),
        ("event_msg", Some("agent_reasoning")),   // thinking
        ("response_item", Some("function_call")), // Read tool
        ("response_item", Some("function_call_output")),
        ("response_item", Some("function_call")), // bash tool with error
        ("response_item", Some("function_call_output")),
        // FileModification is SKIPPED in Codex format
        ("response_item", Some("function_call")), // Terminal command
        ("response_item", Some("function_call_output")),
        ("response_item", Some("message")), // final agent message
        ("event_msg", Some("agent_message")),
    ];

    assert_eq!(
        types.len(),
        expected_types.len(),
        "Expected {} lines (file modification skipped), got {}: {:?}",
        expected_types.len(),
        types.len(),
        types
    );

    for (i, ((actual, actual_payload), (expected, expected_payload))) in
        types.iter().zip(expected_types.iter()).enumerate()
    {
        assert_eq!(actual, expected, "Line {} type mismatch", i);
        assert_eq!(
            actual_payload.as_deref(),
            *expected_payload,
            "Line {} payload.type mismatch",
            i
        );
        assert!(
            !LEGACY_LINE_TYPES.contains(&actual.as_str()),
            "Line {} has the legacy type {}",
            i,
            actual
        );
    }

    // Every function_call is answered by the function_call_output after it.
    let rollout_lines = rollout_lines(&content);
    let tool_calls: Vec<(&str, serde_json::Value, &str)> =
        [idx::LS_CALL, idx::READ_CALL, idx::CARGO_CALL, idx::GIT_CALL]
            .into_iter()
            .map(|i| expect_paired_tool_call(&rollout_lines[i], &rollout_lines[i + 1]))
            .collect();
    let names: Vec<&str> = tool_calls.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(
        names,
        ["Bash", "Read", "bash", "Bash"],
        "Tool calls keep the recorded tool names, in event order"
    );

    let (_, read_args, read_output) = &tool_calls[1];
    assert_eq!(
        read_args["file_path"], "/home/user/my-project/src/main.rs",
        "Read function_call should carry the recorded arguments"
    );
    assert_eq!(
        *read_output, "fn main() {\n    println!(\"Hello, Codex!\");\n}",
        "Read function_call_output should preserve the recorded tool result"
    );

    // All call ids are distinct.
    let mut call_ids: Vec<&str> = [idx::LS_CALL, idx::READ_CALL, idx::CARGO_CALL, idx::GIT_CALL]
        .into_iter()
        .map(|i| expect_function_call(&rollout_lines[i]).2)
        .collect();
    call_ids.sort_unstable();
    call_ids.dedup();
    assert_eq!(call_ids.len(), 4, "Each tool call has its own call_id");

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

/// Validates message rollout item structure.
///
/// An assistant message is written as:
/// - a `response_item` with payload.type "message", payload.role "assistant"
///   and payload.content a single `output_text` part carrying the text
/// - followed by an `event_msg` with payload.type "agent_message" and
///   payload.message carrying the same text
#[test]
fn e2e_codex_message_item_structure() {
    use full_timeline_lines as idx;

    init_tracing();
    tracing::info!("Test: e2e_codex_message_item_structure");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);
    let raw = raw_lines(&content);
    let first_text = "I'll help you analyze this codebase. Let me start by listing the files.";
    let final_text = "I've fixed the compilation error. The build should now succeed.";

    for (message_idx, event_idx, expected_text) in [
        (idx::FIRST_MESSAGE, idx::FIRST_MESSAGE_EVENT, first_text),
        (idx::FINAL_MESSAGE, idx::FINAL_MESSAGE_EVENT, final_text),
    ] {
        // The model-visible message
        let (role, parts) = expect_message(&lines[message_idx]);
        assert_eq!(role, "assistant", "Role should be 'assistant'");
        assert_eq!(
            parts,
            [CodexResponseContent::OutputText {
                text: expected_text.to_string()
            }],
            "An assistant message is one output_text part with the text"
        );

        // The raw JSON shape Codex reads
        let raw_message = &raw[message_idx];
        assert_eq!(raw_message["type"], "response_item");
        assert_eq!(raw_message["payload"]["type"], "message");
        assert_eq!(raw_message["payload"]["role"], "assistant");
        assert_eq!(raw_message["payload"]["content"][0]["type"], "output_text");
        assert_eq!(raw_message["payload"]["content"][0]["text"], expected_text);

        // The agent_message event that follows it
        let event = expect_event(&lines[event_idx]);
        assert_eq!(event.kind.as_deref(), Some("agent_message"));
        assert_eq!(event.message.as_deref(), Some(expected_text));
        assert!(
            event.text.is_none(),
            "agent_message carries message, not text"
        );
        assert_eq!(
            lines[event_idx].timestamp, lines[message_idx].timestamp,
            "The event is recorded at the message's time"
        );

        tracing::info!(
            "Message item validated: role={}, content_parts={}",
            role,
            parts.len()
        );
    }
}

/// Validates thinking messages are written only as an `agent_reasoning`
/// event: never as a model-visible response item.
#[test]
fn e2e_codex_thinking_message_structure() {
    use full_timeline_lines as idx;

    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);
    let thinking =
        "I can see main.rs and lib.rs. Let me examine the main file to understand the entry point.";

    let event = expect_event(&lines[idx::REASONING]);
    assert_eq!(
        event.kind.as_deref(),
        Some("agent_reasoning"),
        "Thinking is an agent_reasoning event"
    );
    assert_eq!(
        event.text.as_deref(),
        Some(thinking),
        "The reasoning text is preserved verbatim"
    );
    assert!(
        event.message.is_none(),
        "agent_reasoning carries text, not message"
    );

    let raw = raw_lines(&content);
    assert_eq!(raw[idx::REASONING]["type"], "event_msg");
    assert_eq!(raw[idx::REASONING]["payload"]["type"], "agent_reasoning");
    assert_eq!(raw[idx::REASONING]["payload"]["text"], thinking);

    // No response item (and in particular no `reasoning` item) carries the
    // thinking text.
    for (i, line) in raw.iter().enumerate() {
        if line["type"] == "response_item" {
            assert_ne!(
                line["payload"]["type"], "reasoning",
                "Line {} is a reasoning response item",
                i
            );
            assert!(
                !line.to_string().contains("Let me examine the main file"),
                "Line {} carries the thinking text in a response item: {}",
                i,
                line
            );
        }
    }
    let reasoning_events = lines
        .iter()
        .filter(|line| {
            matches!(&line.item, CodexRolloutItem::EventMsg { payload }
                if payload.kind.as_deref() == Some("agent_reasoning"))
        })
        .count();
    assert_eq!(
        reasoning_events, 1,
        "One thinking message, one reasoning event"
    );
}

/// Validates the structure of a Bash tool execution.
///
/// A Bash tool call is written as a `response_item` with:
/// - payload.type: "function_call"
/// - payload.name: "Bash"
/// - payload.call_id: unique identifier starting with "call_"
/// - payload.arguments: the recorded arguments (command and cwd) as a JSON
///   string
///
/// followed by a `response_item` with payload.type "function_call_output",
/// the same call_id, and the command output.
#[test]
fn e2e_codex_bash_function_call_structure() {
    use full_timeline_lines as idx;

    init_tracing();
    tracing::info!("Test: e2e_codex_bash_function_call_structure");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);

    // The function_call for "ls -la src/" and its output
    let (name, args, output) =
        expect_paired_tool_call(&lines[idx::LS_CALL], &lines[idx::LS_OUTPUT]);
    assert_eq!(name, "Bash", "The tool name is 'Bash'");
    assert_eq!(
        args,
        serde_json::json!({
            "command": "ls -la src/",
            "cwd": "/home/user/my-project"
        }),
        "The arguments are the recorded ones (command and cwd)"
    );
    assert!(
        output.contains("main.rs") && output.contains("lib.rs"),
        "Output should contain the file listing, got: {}",
        output
    );
    assert!(
        output.starts_with("total 24\n"),
        "The output is the recorded one, verbatim"
    );

    // The raw JSON shape Codex reads: arguments is a JSON-encoded string.
    let raw = raw_lines(&content);
    assert_eq!(raw[idx::LS_CALL]["type"], "response_item");
    assert_eq!(raw[idx::LS_CALL]["payload"]["type"], "function_call");
    assert!(
        raw[idx::LS_CALL]["payload"]["arguments"].is_string(),
        "arguments is a JSON string"
    );
    assert_eq!(raw[idx::LS_OUTPUT]["type"], "response_item");
    assert_eq!(
        raw[idx::LS_OUTPUT]["payload"]["type"],
        "function_call_output"
    );
    assert_eq!(
        raw[idx::LS_OUTPUT]["payload"]["call_id"],
        raw[idx::LS_CALL]["payload"]["call_id"]
    );

    tracing::info!(
        "Bash function_call validated: command={}, output_len={}",
        args["command"],
        output.len()
    );
}

/// Validates a failed tool execution: the call is written like any other,
/// and its error output is preserved in the paired function_call_output (a
/// failure is not encoded as a status).
#[test]
fn e2e_codex_failed_tool_output_preserved() {
    use full_timeline_lines as idx;

    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);

    let (name, args, output) =
        expect_paired_tool_call(&lines[idx::CARGO_CALL], &lines[idx::CARGO_OUTPUT]);
    assert_eq!(name, "bash", "The recorded tool name is kept");
    assert_eq!(
        args,
        serde_json::json!({ "command": "cargo build --release" }),
        "The recorded arguments are kept"
    );
    assert_eq!(
        output, "error[E0425]: cannot find value `x` in this scope",
        "The error output should be preserved verbatim"
    );

    // No status field is written for the failure.
    let raw = raw_lines(&content);
    assert!(
        raw[idx::CARGO_CALL]["payload"].get("status").is_none()
            && raw[idx::CARGO_OUTPUT]["payload"].get("status").is_none(),
        "A failure is not encoded as a status"
    );
}

/// Validates FunctionCall rollout item structure.
///
/// A non-Bash tool call is a `response_item` with:
/// - payload.type: "function_call"
/// - payload.name: function/tool name
/// - payload.arguments: JSON-encoded arguments string
/// - payload.call_id: unique identifier
#[test]
fn e2e_codex_function_call_structure() {
    use full_timeline_lines as idx;

    init_tracing();
    tracing::info!("Test: e2e_codex_function_call_structure");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);

    // The function_call for the "Read" tool
    let (name, args, call_id) = expect_function_call(&lines[idx::READ_CALL]);

    // Verify name
    assert_eq!(name, "Read", "Function name should be 'Read'");

    // Verify call_id format
    assert!(
        call_id.starts_with("call_"),
        "call_id should start with 'call_'"
    );

    // Verify arguments are the recorded ones
    assert!(
        args.get("file_path").is_some(),
        "Arguments should contain file_path"
    );
    assert_eq!(
        args,
        serde_json::json!({ "file_path": "/home/user/my-project/src/main.rs" })
    );

    // The raw JSON shape Codex reads
    let raw = &raw_lines(&content)[idx::READ_CALL];
    assert_eq!(raw["type"], "response_item");
    assert_eq!(raw["payload"]["type"], "function_call");
    assert_eq!(raw["payload"]["name"], "Read");
    assert_eq!(raw["payload"]["call_id"], call_id);
    let raw_arguments = raw["payload"]["arguments"].as_str().expect("arguments is a JSON string");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(raw_arguments).expect("JSON"),
        args
    );

    // The paired output answers this call with the tool result.
    let (output_call_id, output) = expect_function_call_output(&lines[idx::READ_OUTPUT]);
    assert_eq!(output_call_id, call_id, "The output answers the Read call");
    assert_eq!(output, "fn main() {\n    println!(\"Hello, Codex!\");\n}");

    tracing::info!(
        "FunctionCall validated: name={}, call_id={}, args={}",
        name,
        call_id,
        args
    );
}

// ============================================================================
// E2E Test: Tool Calls and Outputs Validation
// ============================================================================

/// Validates the tool mapping: Bash maps to a function_call named Bash with
/// the command in its arguments, paired with a function_call_output carrying
/// the tool output, exactly like every other tool.
#[test]
fn e2e_codex_bash_maps_to_function_call() {
    init_tracing();
    tracing::info!("Test: e2e_codex_bash_maps_to_function_call");

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_tool_focused_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);
    assert_eq!(
        lines.len(),
        1 + 2 * timeline.len(),
        "header + a function_call and its output per tool"
    );

    // Bash is a function_call named Bash, with the command in its arguments.
    let (bash_name, bash_args, bash_output) = expect_paired_tool_call(&lines[1], &lines[2]);
    assert_eq!(
        bash_name, "Bash",
        "Bash tool should be a function_call named Bash"
    );
    assert_eq!(
        bash_args["command"], "echo 'Hello World'",
        "The command is in the arguments"
    );
    assert_eq!(
        bash_output, "Hello World",
        "Bash output is in the paired output"
    );

    // Non-Bash tools are function_call entries paired with outputs too.
    let (edit_name, edit_args, _) = expect_paired_tool_call(&lines[3], &lines[4]);
    assert_eq!(edit_name, "Edit");
    assert_eq!(
        edit_args,
        serde_json::json!({
            "file_path": "test.txt",
            "old_string": "old",
            "new_string": "new"
        })
    );
    let (glob_name, glob_args, _) = expect_paired_tool_call(&lines[5], &lines[6]);
    assert_eq!(glob_name, "Glob");
    assert_eq!(glob_args, serde_json::json!({ "pattern": "**/*.rs" }));

    // No legacy item type is written for any tool.
    for (i, raw) in raw_lines(&content).iter().enumerate().skip(1) {
        assert_eq!(raw["type"], "response_item", "Line {} type", i);
    }

    tracing::info!(
        "Tool mapping validated: Bash, Edit and Glob -> function_call + function_call_output"
    );
}

/// Validates that tool execution outputs are preserved, each in the
/// function_call_output paired with its function_call.
#[test]
fn e2e_codex_tool_output_preservation() {
    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_tool_focused_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);

    for (call_idx, expected_name, expected_output) in [
        (1, "Bash", "Hello World"),
        (3, "Edit", "Edit applied"),
        (5, "Glob", "src/main.rs\nsrc/lib.rs"),
    ] {
        let (name, args, output) = expect_paired_tool_call(&lines[call_idx], &lines[call_idx + 1]);
        assert_eq!(name, expected_name);
        assert!(
            args.as_object().is_some_and(|args| !args.is_empty()),
            "{} arguments should be preserved",
            name
        );
        assert_eq!(
            output, expected_output,
            "{} output should be preserved",
            name
        );
    }
}

/// Validates the TerminalCommand mapping: a `Bash` function_call whose
/// arguments carry the command joined with its args, paired with a
/// function_call_output stating how the command exited (`exit code N`, or
/// `terminated by a signal` when there is no exit code).
#[test]
fn e2e_codex_terminal_command_to_bash_function_call() {
    use full_timeline_lines as idx;

    init_tracing();

    let writer = CodexSessionWriter::new("0.1.0".to_string());
    let timeline = create_codex_test_timeline();

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let lines = rollout_lines(&content);

    // The "git status" terminal command
    let (name, args, output) =
        expect_paired_tool_call(&lines[idx::GIT_CALL], &lines[idx::GIT_OUTPUT]);
    assert_eq!(name, "Bash", "A terminal command is a Bash function_call");
    assert_eq!(
        args,
        serde_json::json!({ "command": "git status" }),
        "Terminal command should be combined with args"
    );
    assert_eq!(output, "exit code 0", "The output states the exit code");

    // A failing command, a command killed by a signal, and one without args
    let metadata = SessionMetadata::new("terminal-test".to_string(), PathBuf::from("/workspace"));
    let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);
    for (i, (command, args, exit_code)) in [
        ("cargo", vec!["test", "--release"], Some(101)),
        ("sleep", vec!["100"], None),
        ("pwd", vec![], Some(0)),
    ]
    .into_iter()
    .enumerate()
    {
        timeline.push_event(ObservedEvent::new(
            format!("term-{}", i),
            ObservedEventKind::TerminalCommand {
                command: command.to_string(),
                args: args.into_iter().map(str::to_string).collect(),
                exit_code,
                stdout_bytes: 0,
                stderr_bytes: 0,
            },
            i as u64 * 100,
        ));
    }
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");
    let lines = rollout_lines(&content);
    assert_eq!(
        lines.len(),
        1 + 2 * 3,
        "header + a call and output per command"
    );
    for (call_idx, expected_command, expected_output) in [
        (1, "cargo test --release", "exit code 101"),
        (3, "sleep 100", "terminated by a signal"),
        (5, "pwd", "exit code 0"),
    ] {
        let (name, args, output) = expect_paired_tool_call(&lines[call_idx], &lines[call_idx + 1]);
        assert_eq!(name, "Bash");
        assert_eq!(args, serde_json::json!({ "command": expected_command }));
        assert_eq!(output, expected_output);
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

    // Trim to the header + the first 3 lines after it (kept verbatim)
    let trim_to = 3;
    let trimmed = writer
        .trim_session_file(&session_file, trim_to, &timeline)
        .expect("Failed to trim session file");

    // Verify trimmed content
    let trimmed_str = trimmed.as_str().expect("Trimmed should be UTF-8");
    let trimmed_lines: Vec<&str> = trimmed_str.lines().collect();

    // Should have session_meta header + trim_to lines
    assert_eq!(
        trimmed_lines.len(),
        trim_to + 1, // +1 for header
        "Trimmed session should have {} lines (1 header + {} lines), got {}",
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

    // The trimmed rollout reports the thread its header records.
    assert_eq!(
        trimmed.native_session_id, full_content.native_session_id,
        "Trimmed content should report the header's thread id"
    );

    tracing::info!(
        "trim_session_file validated: {} -> {} lines",
        full_lines_count,
        trimmed_lines.len()
    );
}

/// Validates inject_message appends a user turn correctly: the user message
/// response item the model sees, then the user_message event.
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
    let original_text = content.as_str().unwrap().to_string();
    let original_lines = original_text.lines().count();
    let original_checksum = content.checksum.clone();
    let original_thread_id = content.native_session_id.clone();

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

    // The existing lines are untouched.
    let new_text = content.as_str().unwrap();
    assert!(
        new_text.starts_with(&original_text),
        "Injection only appends"
    );
    assert_eq!(
        content.native_session_id, original_thread_id,
        "Injection does not change the thread"
    );

    // Verify line count increased by the two lines of a user turn
    let lines = rollout_lines(&content);
    assert_eq!(
        lines.len(),
        original_lines + 2,
        "Should have two more lines after injection"
    );

    // The user message the model sees
    let (role, parts) = expect_message(&lines[original_lines]);
    assert_eq!(role, "user", "Injected message should have role 'user'");
    assert_eq!(
        parts,
        [CodexResponseContent::InputText {
            text: user_prompt.to_string()
        }],
        "Injected message is one input_text part with the prompt"
    );

    // The user_message event that follows it
    let event = expect_event(&lines[original_lines + 1]);
    assert_eq!(event.kind.as_deref(), Some("user_message"));
    assert_eq!(event.message.as_deref(), Some(user_prompt));

    // The raw JSON shape Codex reads
    let raw = raw_lines(&content);
    let raw_message = &raw[original_lines];
    assert_eq!(raw_message["type"], "response_item");
    assert_eq!(raw_message["payload"]["type"], "message");
    assert_eq!(raw_message["payload"]["role"], "user");
    assert_eq!(raw_message["payload"]["content"][0]["type"], "input_text");
    assert_eq!(raw_message["payload"]["content"][0]["text"], user_prompt);
    assert_eq!(raw[original_lines + 1]["type"], "event_msg");
    assert_eq!(raw[original_lines + 1]["payload"]["type"], "user_message");

    tracing::info!(
        "inject_message validated: {} -> {} lines, message='{}'",
        original_lines,
        lines.len(),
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
    assert!(content.verify_checksum(), "Checksum should be valid");

    // Verify line count: each user turn is two lines
    let lines = rollout_lines(&content);
    assert_eq!(
        lines.len(),
        1 + 2 * messages.len(),
        "Should have header + 2 lines for each of {} messages",
        messages.len()
    );
    assert!(
        matches!(lines[0].item, CodexRolloutItem::SessionMeta { .. }),
        "The header stays first"
    );

    // Verify each injected message, in order
    for (i, expected_msg) in messages.iter().enumerate() {
        let line_idx = 1 + 2 * i; // Skip header
        let (role, parts) = expect_message(&lines[line_idx]);
        assert_eq!(role, "user", "Line {} role", line_idx);
        assert_eq!(
            parts,
            [CodexResponseContent::InputText {
                text: expected_msg.to_string()
            }],
            "Line {} content",
            line_idx
        );

        let event = expect_event(&lines[line_idx + 1]);
        assert_eq!(
            event.kind.as_deref(),
            Some("user_message"),
            "Line {} event type",
            line_idx + 1
        );
        assert_eq!(
            event.message.as_deref(),
            Some(*expected_msg),
            "Line {} event message",
            line_idx + 1
        );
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

        // Only the shapes current Codex reads are written.
        match &parsed.item {
            CodexRolloutItem::SessionMeta { .. } => {
                assert_eq!(i, 0, "Only the first line is session_meta");
            }
            CodexRolloutItem::ResponseItem { .. } | CodexRolloutItem::EventMsg { .. } => {
                assert!(i > 0, "The first line must be session_meta");
            }
            other => panic!("Line {} is a legacy item: {:?}", i, other),
        }

        // Re-serialize
        let re_serialized = serde_json::to_string(&parsed)
            .unwrap_or_else(|_| panic!("Failed to re-serialize line {}", i));

        // Re-parse
        let re_parsed: CodexRolloutLine = serde_json::from_str(&re_serialized)
            .unwrap_or_else(|_| panic!("Failed to re-parse line {}", i));

        // The whole line (timestamp, ids, payload) survives the round trip.
        assert_eq!(parsed, re_parsed, "Round trip mismatch at line {}", i);

        // And the re-serialized JSON is the written JSON.
        let written: serde_json::Value = serde_json::from_str(line).unwrap();
        let rewritten: serde_json::Value = serde_json::from_str(&re_serialized).unwrap();
        assert_eq!(
            written, rewritten,
            "Re-serialized JSON differs from the written JSON at line {}",
            i
        );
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
                source: Some("cli".to_string()),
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
            kind: Some("agent_message".to_string()),
            message: Some("Task completed".to_string()),
            text: None,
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

    // Both should generate the same header for the same input. The recorded
    // session ID is not a UUID, so each generated rollout is a new thread
    // with a fresh UUID; everything else is identical.
    let timeline = create_empty_codex_timeline();

    let content1 = writer1
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Writer1 failed");
    let content2 = writer2
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Writer2 failed");

    let id1 = assert_fresh_thread_id(&content1, "codex-empty-session");
    let id2 = assert_fresh_thread_id(&content2, "codex-empty-session");
    assert_ne!(id1, id2, "Each generated rollout is a new thread");

    let line1 = rollout_lines(&content1).remove(0);
    let line2 = rollout_lines(&content2).remove(0);

    match (&line1.item, &line2.item) {
        (
            CodexRolloutItem::SessionMeta { payload: p1 },
            CodexRolloutItem::SessionMeta { payload: p2 },
        ) => {
            assert_eq!(p1.meta.cli_version, "1.0.0");
            assert_eq!(p1.meta.cli_version, p2.meta.cli_version);
            assert_eq!(p1.meta.timestamp, p2.meta.timestamp);
            assert_eq!(p1.meta.cwd, p2.meta.cwd);
            assert_eq!(p1.meta.originator, p2.meta.originator);
            assert_eq!(p1.meta.source, p2.meta.source);
            assert_eq!(p1.git, p2.git);
        }
        _ => panic!("Both should produce SessionMeta"),
    }

    // A recorded session ID that is a UUID is the thread id of both.
    let uuid_session = "0199f0a0-1111-7222-8333-444455556666";
    let timeline = ObservedEventTimeline::new(
        AgentType::Codex,
        SessionMetadata::new(uuid_session.to_string(), PathBuf::from("/workspace")),
    );
    for writer in [&writer1, &writer2] {
        let content =
            writer.generate_session_file(&timeline, 0, &timeline.session).expect("generate");
        assert_eq!(content.native_session_id.as_deref(), Some(uuid_session));
        match &rollout_lines(&content)[0].item {
            CodexRolloutItem::SessionMeta { payload } => {
                assert_eq!(payload.meta.id, uuid_session);
            }
            other => panic!("Expected SessionMeta, got: {:?}", other),
        }
    }
}

/// Helper to create a CodexRolloutLine with current timestamp for testing.
fn create_rollout_line(item: CodexRolloutItem) -> CodexRolloutLine {
    CodexRolloutLine {
        timestamp: Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        item,
    }
}
