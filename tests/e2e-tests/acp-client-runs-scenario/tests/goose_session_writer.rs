// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Structural Validation Tests for GooseSessionWriter (SW1)
//!
//! These tests verify that [`GooseSessionWriter`] produces a valid, resumable
//! Goose `sessions.db` SQLite database.
//!
//! # Goose session format (matched from current goose 1.2x+)
//!
//! Current goose persists every session into a single SQLite `sessions.db`
//! (schema version 15) at `<XDG_DATA_HOME>/goose/sessions/sessions.db`
//! (Linux: `~/.local/share/goose/sessions/sessions.db`). The reverse-engineered
//! per-session JSONL format is a one-time legacy importer that modern goose will
//! not resume from, so the writer targets the SQLite store exclusively.
//!
//! Sessions span two tables that matter for resume:
//!
//! - `sessions(id, name, description, user_set_name, session_type, working_dir,
//!   created_at, updated_at, …, goose_mode, …)`
//! - `messages(id, message_id, session_id, role, content_json, created_timestamp,
//!   timestamp, tokens, metadata_json)` — `content_json` is a JSON array of
//!   serde-tagged `MessageContent` blocks.
//!
//! ## `content_json` block shapes (serde-tagged, `rename_all = "camelCase"`)
//!
//! - text:         `{"type":"text","text":"…"}`
//! - toolRequest:  `{"type":"toolRequest","id":"call_…",
//!                    "toolCall":{"status":"success",
//!                                "value":{"name":"developer__shell",
//!                                         "arguments":{…}}}}`
//! - toolResponse: `{"type":"toolResponse","id":"call_…",
//!                    "toolResult":{"status":"success",
//!                                  "value":{"content":[{"type":"text",
//!                                           "text":"…"}],"isError":false}}}`
//!
//! # Test coverage
//!
//! SQLite validity + schema version 15, session id/working_dir, message roles,
//! content_json block shapes (text/toolRequest/toolResponse), tool id pairing +
//! uniqueness, tool-name mapping (Bash -> developer__shell, file tools ->
//! developer__text_editor), storage path + file extension, thinking exclusion,
//! trim/inject, empty/out-of-bounds handling, error tool result, and a
//! write->read round trip through the production `GooseSessionWatcher`.
//!
//! # References
//!
//! - Goose project: https://github.com/block/goose
//! - GooseSessionWriter implementation: crates/ah-agents/src/goose/session_writer.rs

use ah_agents::goose::GooseSessionWriter;
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use rusqlite::Connection;
use std::collections::HashSet;
use std::path::Path;
use tempfile::TempDir;

const SQLITE_MIME_TYPE: &str = "application/x-sqlite3";

/// Goose SQLite schema version the writer emits (matches goose's
/// `CURRENT_SCHEMA_VERSION`).
const GOOSE_SCHEMA_VERSION: i32 = 15;

/// Initialize logging for tests with environment filter support.
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

// ============================================================================
// SQLite parsing utilities
// ============================================================================

/// A message read back from a `sessions.db`: its role plus its ordered
/// `content_json` blocks.
#[derive(Debug, Clone)]
struct ParsedMessage {
    role: String,
    content: Vec<serde_json::Value>,
}

/// Open a `sessions.db` from raw bytes. The returned `TempDir` must outlive the
/// connection.
fn open_db(content: &[u8]) -> (Connection, TempDir) {
    assert!(
        content.starts_with(b"SQLite format 3\0"),
        "Goose writer output must be a SQLite database"
    );
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("sessions.db");
    std::fs::write(&path, content).expect("write db bytes");
    let conn = Connection::open(&path).expect("open sessions.db");
    (conn, dir)
}

/// Read `(session_id, working_dir, messages)` from a `sessions.db`.
fn read_session(content: &[u8]) -> (String, String, Vec<ParsedMessage>) {
    let (conn, _dir) = open_db(content);
    let (session_id, working_dir): (String, String) = conn
        .query_row(
            "SELECT id, working_dir FROM sessions \
             ORDER BY updated_at DESC, created_at DESC, id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("session row");

    let mut stmt = conn
        .prepare(
            "SELECT role, content_json FROM messages \
             WHERE session_id = ?1 ORDER BY created_timestamp, id",
        )
        .expect("prepare message read");
    let rows: Vec<(String, String)> = stmt
        .query_map([&session_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .expect("query messages")
        .map(|r| r.expect("message row"))
        .collect();

    let messages = rows
        .into_iter()
        .map(|(role, content_json)| ParsedMessage {
            role,
            content: serde_json::from_str(&content_json).expect("content_json JSON"),
        })
        .collect();
    (session_id, working_dir, messages)
}

/// Collect every content block matching `type` across all messages.
fn blocks_of_type<'a>(
    messages: &'a [ParsedMessage],
    block_type: &str,
) -> Vec<&'a serde_json::Value> {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some(block_type))
        .collect()
}

// ============================================================================
// Test Timeline Builders
// ============================================================================

/// Create a comprehensive test timeline with multiple event types.
fn create_comprehensive_goose_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "goose-e2e-test-session-001".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("main")
    .with_model("claude-3-5-sonnet-20241022")
    .with_provider("anthropic");

    let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);

    // Event 0: Assistant message - greeting
    timeline.push_event(ObservedEvent::new(
        "evt-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you analyze this codebase.".to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Event 1: Bash tool execution (maps to developer__shell)
    timeline.push_event(ObservedEvent::new(
        "evt-002".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({
                "command": "ls -la src/"
            }),
            result: ToolResult::success("total 24\n-rw-r--r-- 1 user user 1234 main.rs"),
            duration_ms: 42,
        },
        100,
    ));

    // Event 2: Read tool execution (maps to developer__text_editor)
    timeline.push_event(ObservedEvent::new(
        "evt-003".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("src/main.rs").to_string_lossy()
            }),
            result: ToolResult::success("fn main() {\n    println!(\"Hello!\");\n}"),
            duration_ms: 15,
        },
        200,
    ));

    // Event 3: Assistant message - analysis
    timeline.push_event(ObservedEvent::new(
        "evt-004".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I've analyzed the file structure.".to_string(),
            is_thinking: false,
        },
        300,
    ));

    // Event 4: Tool execution with error result
    timeline.push_event(ObservedEvent::new(
        "evt-005".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "bash".to_string(), // lowercase to test case-insensitivity
            args: serde_json::json!({
                "command": "cat /nonexistent/file.txt"
            }),
            result: ToolResult::error("cat: /nonexistent/file.txt: No such file or directory"),
            duration_ms: 5,
        },
        400,
    ));

    // Event 5: Final assistant message
    timeline.push_event(ObservedEvent::new(
        "evt-006".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Task completed with one error.".to_string(),
            is_thinking: false,
        },
        500,
    ));

    timeline
}

/// Create a timeline with thinking messages to test their exclusion.
fn create_goose_timeline_with_thinking(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "goose-thinking-test".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("claude-3-5-sonnet-20241022")
    .with_provider("anthropic");

    let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);

    // Thinking message (should be excluded)
    timeline.push_event(ObservedEvent::new(
        "evt-thinking-1".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Let me analyze this step by step...".to_string(),
            is_thinking: true,
        },
        0,
    ));

    // Regular message (should be included)
    timeline.push_event(ObservedEvent::new(
        "evt-regular-1".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I understand what you need.".to_string(),
            is_thinking: false,
        },
        100,
    ));

    // Tool execution
    timeline.push_event(ObservedEvent::new(
        "evt-tool-1".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({ "command": "echo hello" }),
            result: ToolResult::success("hello"),
            duration_ms: 10,
        },
        200,
    ));

    timeline
}

/// Create a timeline with multiple tool types for tool name mapping tests.
fn create_multi_tool_goose_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "goose-multi-tool-test".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("claude-3-5-sonnet-20241022");

    let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);

    // All file-related tools should map to developer__text_editor
    let file_tools = ["Read", "Write", "Edit", "Grep", "Glob"];

    for (i, tool_name) in file_tools.iter().enumerate() {
        timeline.push_event(ObservedEvent::new(
            format!("evt-tool-{}", i),
            ObservedEventKind::ToolExecution {
                tool_name: tool_name.to_string(),
                args: serde_json::json!({ "path": "test.txt" }),
                result: ToolResult::success("result"),
                duration_ms: 10,
            },
            (i * 100) as u64,
        ));
    }

    timeline
}

// ============================================================================
// E2E Test: Root SQLite structure + schema version
// ============================================================================

/// The writer emits a SQLite `sessions.db` (schema version 15) with a `sessions`
/// row carrying the caller's id and working dir.
#[test]
fn e2e_goose_session_root_structure() {
    init_logging();
    tracing::info!("Test: e2e_goose_session_root_structure");

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate session file");

    assert_eq!(content.mime_type, SQLITE_MIME_TYPE);
    assert!(content.verify_checksum(), "checksum should be valid");
    assert!(
        content.bytes.starts_with(b"SQLite format 3\0"),
        "output must be a SQLite database"
    );

    let (conn, _dir) = open_db(&content.bytes);
    let version: i32 = conn
        .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
        .expect("schema_version");
    assert_eq!(version, GOOSE_SCHEMA_VERSION, "schema version should be 15");

    for table in ["schema_version", "sessions", "messages"] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |r| r.get(0),
            )
            .unwrap_or(0);
        assert_eq!(exists, 1, "sessions.db should contain a `{table}` table");
    }

    let (session_id, working_dir, messages) = read_session(&content.bytes);
    assert_eq!(session_id, "goose-e2e-test-session-001");
    assert_eq!(working_dir, temp_dir.path().to_string_lossy());
    assert!(!messages.is_empty(), "session should have messages");
}

/// The session id is the caller-provided id verbatim.
#[test]
fn e2e_goose_session_id_format() {
    init_logging();
    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (session_id, _, _) = read_session(&content.bytes);
    assert_eq!(session_id, "goose-e2e-test-session-001");
}

/// The `sessions` row records the workspace directory (metadata cwd).
#[test]
fn e2e_goose_metadata_preservation() {
    init_logging();
    tracing::info!("Test: e2e_goose_metadata_preservation");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (session_id, working_dir, _) = read_session(&content.bytes);
    assert_eq!(session_id, "goose-e2e-test-session-001");
    assert_eq!(working_dir, temp_dir.path().to_string_lossy());
}

// ============================================================================
// E2E Test: Message Role Validation
// ============================================================================

/// Message roles are the canonical user/assistant. Assistant turns carry text
/// and toolRequest blocks; the matching toolResponse is a user-role message.
#[test]
fn e2e_goose_message_roles() {
    init_logging();
    tracing::info!("Test: e2e_goose_message_roles");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);

    for (i, msg) in messages.iter().enumerate() {
        assert!(
            msg.role == "user" || msg.role == "assistant",
            "Message {i} has invalid role: '{}'",
            msg.role
        );
    }

    assert!(
        messages.iter().any(|m| m.role == "assistant"),
        "should have assistant messages"
    );
    // Tool responses are emitted as user-role messages.
    assert!(
        messages.iter().any(|m| m.role == "user"),
        "tool responses should produce user-role messages"
    );
}

// ============================================================================
// E2E Test: Content Block Types Validation
// ============================================================================

/// Validates the text content block structure.
#[test]
fn e2e_goose_text_content_block() {
    init_logging();
    tracing::info!("Test: e2e_goose_text_content_block");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);

    // The first message is the assistant greeting (a single text block).
    let text_message = &messages[0];
    assert_eq!(text_message.role, "assistant");
    assert_eq!(text_message.content.len(), 1, "greeting has one block");
    let block = &text_message.content[0];
    assert_eq!(block["type"], "text");
    assert_eq!(block["text"], "I'll help you analyze this codebase.");
}

/// Validates the toolRequest content block structure (goose `{status,value}`
/// shape).
#[test]
fn e2e_goose_tool_request_content_block() {
    init_logging();
    tracing::info!("Test: e2e_goose_tool_request_content_block");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);
    let requests = blocks_of_type(&messages, "toolRequest");
    assert!(!requests.is_empty(), "should have toolRequest blocks");

    // The first request corresponds to the Bash execution.
    let req = requests[0];
    assert_eq!(req["type"], "toolRequest");
    let id = req["id"].as_str().expect("toolRequest id");
    assert!(
        id.starts_with("call_"),
        "tool id should start with 'call_', got: {id}"
    );
    assert_eq!(req["toolCall"]["status"], "success");
    assert_eq!(
        req["toolCall"]["value"]["name"], "developer__shell",
        "Bash should map to developer__shell"
    );
    assert!(
        req["toolCall"]["value"]["arguments"]["command"].is_string(),
        "arguments should carry the command"
    );
}

/// Validates the toolResponse content block structure.
#[test]
fn e2e_goose_tool_response_content_block() {
    init_logging();
    tracing::info!("Test: e2e_goose_tool_response_content_block");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);
    let responses = blocks_of_type(&messages, "toolResponse");
    assert!(!responses.is_empty(), "should have toolResponse blocks");

    let resp = responses[0];
    assert_eq!(resp["type"], "toolResponse");
    let id = resp["id"].as_str().expect("toolResponse id");
    assert!(
        id.starts_with("call_"),
        "response id should start with 'call_'"
    );
    assert_eq!(resp["toolResult"]["status"], "success");
    assert_eq!(resp["toolResult"]["value"]["isError"], false);
    let text = resp["toolResult"]["value"]["content"][0]["text"]
        .as_str()
        .expect("response text");
    assert!(
        text.contains("main.rs"),
        "tool response content should contain expected output: {text}"
    );
}

// ============================================================================
// E2E Test: Tool ID Pairing + Uniqueness
// ============================================================================

/// Each toolResponse immediately follows its toolRequest and reuses the same id.
#[test]
fn e2e_goose_tool_id_pairing() {
    init_logging();
    tracing::info!("Test: e2e_goose_tool_id_pairing");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);

    let mut request_ids: Vec<(usize, String)> = Vec::new();
    let mut response_ids: Vec<(usize, String)> = Vec::new();
    for (i, msg) in messages.iter().enumerate() {
        for b in &msg.content {
            match b.get("type").and_then(|v| v.as_str()) {
                Some("toolRequest") => request_ids.push((i, b["id"].as_str().unwrap().to_string())),
                Some("toolResponse") => {
                    response_ids.push((i, b["id"].as_str().unwrap().to_string()))
                }
                _ => {}
            }
        }
    }

    assert_eq!(
        request_ids.len(),
        response_ids.len(),
        "number of requests and responses should match"
    );
    for ((req_idx, req_id), (resp_idx, resp_id)) in request_ids.iter().zip(response_ids.iter()) {
        assert_eq!(*resp_idx, req_idx + 1, "response should follow its request");
        assert_eq!(req_id, resp_id, "request and response ids should match");
    }
}

/// All tool request ids are unique and carry the `call_` prefix.
#[test]
fn e2e_goose_tool_id_uniqueness() {
    init_logging();

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);
    let ids: Vec<String> = blocks_of_type(&messages, "toolRequest")
        .iter()
        .map(|b| b["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!ids.is_empty(), "should have tool ids");
    let unique: HashSet<&String> = ids.iter().collect();
    assert_eq!(ids.len(), unique.len(), "all tool ids should be unique");
    for id in &ids {
        assert!(
            id.starts_with("call_"),
            "tool id should start with call_: {id}"
        );
    }
}

// ============================================================================
// E2E Test: Tool Name Mapping Validation
// ============================================================================

/// Bash maps to `developer__shell` (case-insensitive).
#[test]
fn e2e_goose_bash_to_developer_shell_mapping() {
    init_logging();
    tracing::info!("Test: e2e_goose_bash_to_developer_shell_mapping");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);
    let shell_calls = blocks_of_type(&messages, "toolRequest")
        .into_iter()
        .filter(|b| b["toolCall"]["value"]["name"] == "developer__shell")
        .count();
    // The comprehensive timeline has two Bash executions ("Bash" and "bash").
    assert!(
        shell_calls >= 2,
        "should have at least 2 developer__shell calls, got {shell_calls}"
    );
}

/// File-related tools map to `developer__text_editor`.
#[test]
fn e2e_goose_file_tools_to_text_editor_mapping() {
    init_logging();
    tracing::info!("Test: e2e_goose_file_tools_to_text_editor_mapping");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_multi_tool_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);
    let editor_calls = blocks_of_type(&messages, "toolRequest")
        .into_iter()
        .filter(|b| b["toolCall"]["value"]["name"] == "developer__text_editor")
        .count();
    // All 5 file tools (Read, Write, Edit, Grep, Glob) map to developer__text_editor.
    assert_eq!(
        editor_calls, 5,
        "all 5 file tools should map to developer__text_editor"
    );
}

// ============================================================================
// E2E Test: Storage Path Pattern + File Extension
// ============================================================================

/// Storage pattern points at the goose sessions dir that holds `sessions.db`.
#[test]
fn e2e_goose_storage_path_pattern() {
    init_logging();
    tracing::info!("Test: e2e_goose_storage_path_pattern");

    let writer = GooseSessionWriter::new();

    let pattern = writer.storage_pattern(Path::new("/home/user/project"));
    let pattern_str = pattern.to_string_lossy().replace('\\', "/");
    // The store's directory is PLATFORM-SPECIFIC: goose resolves it through
    // `etcetera`, whose Windows strategy anchors on %APPDATA% and ignores XDG.
    // See `ah_core::agent_paths` for goose's own resolution.
    let expected_tail = if cfg!(windows) {
        "Block/goose/data/sessions"
    } else {
        ".local/share/goose/sessions"
    };
    assert!(
        pattern_str.ends_with(expected_tail),
        "storage pattern should end with '{expected_tail}', got: {pattern_str}"
    );

    assert_eq!(
        writer.file_extension(),
        "db",
        "file extension should be 'db' (SQLite sessions.db)"
    );
    assert_eq!(
        writer.agent_type(),
        AgentType::Goose,
        "agent type should be Goose"
    );
}

// ============================================================================
// E2E Test: Thinking Messages Exclusion
// ============================================================================

/// Thinking messages are excluded from the synthesized session.
#[test]
fn e2e_goose_thinking_messages_excluded() {
    init_logging();
    tracing::info!("Test: e2e_goose_thinking_messages_excluded");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_goose_timeline_with_thinking(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);

    let all_text: String = messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !all_text.contains("step by step"),
        "thinking content should be excluded"
    );
    assert!(
        all_text.contains("I understand what you need."),
        "regular message should be present"
    );

    // 1 thinking (excluded) + 1 regular + 1 tool (-> toolRequest + toolResponse)
    // = 3 messages.
    assert_eq!(
        messages.len(),
        3,
        "should have 3 messages (thinking excluded)"
    );
}

// ============================================================================
// E2E Test: Trim Functionality
// ============================================================================

/// Trimming keeps only the messages up to the requested boundary.
#[test]
fn e2e_goose_trim_session_file() {
    init_logging();
    tracing::info!("Test: e2e_goose_trim_session_file");

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let full = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate full");
    let (_, _, full_messages) = read_session(&full.bytes);

    let session_file = temp_dir.path().join("sessions.db");
    std::fs::write(&session_file, &full.bytes).expect("write session file");

    let trimmed = writer.trim_session_file(&session_file, 3, &timeline).expect("trim session");
    let (_, _, trimmed_messages) = read_session(&trimmed.bytes);

    assert_eq!(
        trimmed_messages.len(),
        3,
        "trimmed session should have 3 messages"
    );
    for i in 0..3 {
        assert_eq!(
            trimmed_messages[i].role, full_messages[i].role,
            "message {i} role should match"
        );
    }
    assert!(
        trimmed.verify_checksum(),
        "trimmed checksum should be valid"
    );
}

/// Trimming to more messages than exist keeps them all.
#[test]
fn e2e_goose_trim_fewer_than_requested() {
    init_logging();

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    // Generate a session with only the first 2 events.
    let partial = writer
        .generate_session_file(&timeline, 2, &timeline.session)
        .expect("generate partial");
    let (_, _, partial_messages) = read_session(&partial.bytes);

    let session_file = temp_dir.path().join("sessions.db");
    std::fs::write(&session_file, &partial.bytes).expect("write session file");

    let trimmed = writer
        .trim_session_file(&session_file, 10, &timeline)
        .expect("should handle gracefully");
    let (_, _, trimmed_messages) = read_session(&trimmed.bytes);

    assert_eq!(
        trimmed_messages.len(),
        partial_messages.len(),
        "should keep all available messages"
    );
}

// ============================================================================
// E2E Test: Inject Message Functionality
// ============================================================================

/// Injecting a user message appends a trailing user turn.
#[test]
fn e2e_goose_inject_user_message() {
    init_logging();
    tracing::info!("Test: e2e_goose_inject_user_message");

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let before = read_session(&content.bytes).2.len();
    let original_checksum = content.checksum.clone();

    let injected_text = "Please continue with the analysis.";
    writer.inject_message(&mut content, injected_text).expect("inject message");

    assert_ne!(
        content.checksum, original_checksum,
        "checksum should change"
    );
    assert!(content.verify_checksum(), "new checksum should be valid");

    let (_, _, messages) = read_session(&content.bytes);
    assert_eq!(messages.len(), before + 1, "should have one more message");

    let injected = messages.last().unwrap();
    assert_eq!(injected.role, "user", "injected message should be user");
    assert_eq!(injected.content.len(), 1, "should have one content block");
    assert_eq!(
        injected.content[0]["text"], injected_text,
        "injected text should match"
    );
}

/// Validates multiple message injections.
#[test]
fn e2e_goose_inject_multiple_messages() {
    init_logging();

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let mut content =
        writer.generate_session_file(&timeline, 1, &timeline.session).expect("generate");
    let before = read_session(&content.bytes).2.len();

    for msg in ["First follow-up", "Second follow-up", "Third follow-up"] {
        writer.inject_message(&mut content, msg).expect("inject");
    }

    let (_, _, messages) = read_session(&content.bytes);
    assert_eq!(messages.len(), before + 3, "should have 3 more messages");
    for msg in messages.iter().skip(before) {
        assert_eq!(msg.role, "user", "injected messages should be user");
    }
}

// ============================================================================
// E2E Test: Empty Session
// ============================================================================

/// An empty timeline yields a valid db with a session row and no messages.
#[test]
fn e2e_goose_empty_session() {
    init_logging();
    tracing::info!("Test: e2e_goose_empty_session");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("generate empty");

    assert!(content.verify_checksum(), "checksum should be valid");
    let (session_id, _, messages) = read_session(&content.bytes);
    assert_eq!(session_id, "goose-e2e-test-session-001");
    assert!(messages.is_empty(), "empty session should have no messages");
}

// ============================================================================
// E2E Test: Out of Bounds + Nonexistent File Errors
// ============================================================================

/// Out-of-bounds event index is rejected.
#[test]
fn e2e_goose_out_of_bounds_error() {
    init_logging();
    tracing::info!("Test: e2e_goose_out_of_bounds_error");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let result = GooseSessionWriter::new().generate_session_file(&timeline, 100, &timeline.session);

    assert!(result.is_err(), "should error on out-of-bounds index");
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("out of bounds"),
        "error should mention 'out of bounds'"
    );
}

/// Trimming a non-existent file errors.
#[test]
fn e2e_goose_trim_nonexistent_file_error() {
    init_logging();

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let result = GooseSessionWriter::new().trim_session_file(
        Path::new("/nonexistent/path/sessions.db"),
        5,
        &timeline,
    );
    assert!(result.is_err(), "should error for nonexistent file");
}

// ============================================================================
// E2E Test: Error Tool Results
// ============================================================================

/// An error tool result is recorded as an `isError` toolResponse with the error
/// content preserved.
#[test]
fn e2e_goose_error_tool_result() {
    init_logging();
    tracing::info!("Test: e2e_goose_error_tool_result");

    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let (_, _, messages) = read_session(&content.bytes);
    let error_response = blocks_of_type(&messages, "toolResponse")
        .into_iter()
        .find(|b| b["toolResult"]["value"]["isError"] == true);

    assert!(
        error_response.is_some(),
        "should have an error tool response"
    );
    let text = error_response.unwrap()["toolResult"]["value"]["content"][0]["text"]
        .as_str()
        .expect("error content text");
    assert!(
        text.contains("No such file or directory"),
        "error content should be preserved: {text}"
    );
}

// ============================================================================
// E2E Test: Round-Trip Validation (write -> file -> read)
// ============================================================================

/// A generated session can be written to disk, read back, and re-parsed
/// identically.
#[test]
fn e2e_goose_round_trip() {
    init_logging();
    tracing::info!("Test: e2e_goose_round_trip");

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let original = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let session_file = temp_dir.path().join("round_trip.db");
    std::fs::write(&session_file, &original.bytes).expect("write file");
    let read_bytes = std::fs::read(&session_file).expect("read file");

    let (orig_id, _, orig_messages) = read_session(&original.bytes);
    let (read_id, _, read_messages) = read_session(&read_bytes);

    assert_eq!(orig_id, read_id, "session id should match");
    assert_eq!(
        orig_messages.len(),
        read_messages.len(),
        "message count should match"
    );
    for (i, (orig, read)) in orig_messages.iter().zip(read_messages.iter()).enumerate() {
        assert_eq!(orig.role, read.role, "message {i} role should match");
        assert_eq!(
            orig.content, read.content,
            "message {i} content should match"
        );
    }
}

// ============================================================================
// E2E Test: Write -> Read through the production Goose read watcher
// ============================================================================

/// Write -> read through the production Goose read watcher (SQLite path) yields
/// the observed events, confirming write->read identity.
#[tokio::test]
async fn e2e_goose_round_trip_via_watcher() {
    use ah_agents::session_watchers::{GooseSessionWatcher, SessionEntryType, SessionFileWatcher};
    use tokio::time::{Duration, timeout};

    init_logging();
    let temp_dir = TempDir::new().expect("temp dir");
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());
    let content = GooseSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let db_path = temp_dir.path().join("sessions.db");
    std::fs::write(&db_path, &content.bytes).expect("write db");

    let mut watcher = GooseSessionWatcher::new(db_path.clone());
    let mut rx = watcher.start(false).await.expect("start watcher");

    let mut kinds = Vec::new();
    for _ in 0..16 {
        match timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(ev)) => kinds.push(ev.entry_type),
            _ => break,
        }
    }
    watcher.stop().await.expect("stop watcher");

    assert!(
        kinds.iter().any(|k| matches!(k, SessionEntryType::AgentMessage { .. })),
        "expected an AgentMessage event"
    );
    assert!(
        kinds.iter().any(|k| matches!(
            k,
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "developer__shell"
        )),
        "expected a developer__shell ToolUse event"
    );
    assert!(
        kinds.iter().any(|k| matches!(
            k,
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "developer__text_editor"
        )),
        "expected a developer__text_editor ToolUse event"
    );
    assert!(
        kinds.iter().any(|k| matches!(
            k,
            SessionEntryType::ToolResult { is_error, .. } if *is_error
        )),
        "expected an error ToolResult event"
    );
}

// ============================================================================
// E2E Test: Default and Clone Implementations
// ============================================================================

/// Validates the Default implementation.
#[test]
fn e2e_goose_session_writer_default() {
    let writer: GooseSessionWriter = Default::default();
    assert_eq!(writer.agent_type(), AgentType::Goose);
    assert_eq!(writer.file_extension(), "db");
}

/// Validates the Clone implementation.
#[test]
fn e2e_goose_session_writer_clone() {
    let writer1 = GooseSessionWriter::new();
    let writer2 = writer1.clone();

    assert_eq!(writer1.agent_type(), writer2.agent_type());
    assert_eq!(writer1.file_extension(), writer2.file_extension());
}
