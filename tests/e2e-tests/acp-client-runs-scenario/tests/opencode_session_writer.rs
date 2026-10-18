// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Structural Validation Tests for OpenCodeSessionWriter (SW2)
//!
//! These tests verify that [`OpenCodeSessionWriter`] produces a valid, resumable
//! OpenCode `opencode.db` SQLite database.
//!
//! # OpenCode session format (empirically determined, 2026-07)
//!
//! Every in-window opencode release (1.14.x .. 1.17.x) persists sessions to a
//! single SQLite database at `<XDG_DATA_HOME>/opencode/opencode.db`. Sessions
//! span three tables:
//!
//! - `session(id, project_id, slug, directory, title, version, time_created,
//!   time_updated, …)`
//! - `message(id, session_id, time_created, time_updated, data)` — `data` is a
//!   JSON `MessageV2.Info` (role + timing; ids in columns).
//! - `part(id, message_id, session_id, time_created, time_updated, data)` —
//!   `data` is a JSON `MessageV2.Part` (`text` / `tool`; ids in columns).
//!
//! The writer groups a user turn into a standalone `user` message (a single
//! `text` part) and the following assistant turn into one `assistant` message
//! carrying ordered `text` and completed/error `tool` parts. Tool names map to
//! opencode's native lower-case tools (`bash`, `read`, `write`, `edit`, `grep`,
//! `glob`, `list`).
//!
//! # Test coverage
//!
//! Root SQLite structure, session id, message roles, tool parts + callID
//! uniqueness, tool-name mapping, storage path, file extension, thinking
//! exclusion, trim/inject, empty/out-of-bounds handling, error tool result,
//! and a write->read round trip through the production `OpenCodeSessionWatcher`.
//!
//! # References
//!
//! - OpenCode project: https://github.com/sst/opencode
//! - OpenCodeSessionWriter: crates/ah-agents/src/opencode_session/session_writer.rs

use ah_agents::opencode_session::OpenCodeSessionWriter;
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use rusqlite::Connection;
use std::collections::HashSet;
use std::path::Path;
use tempfile::TempDir;

const SQLITE_MIME_TYPE: &str = "application/x-sqlite3";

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

/// A message read back from an `opencode.db`: its role plus its ordered part
/// `data` JSON blocks.
#[derive(Debug, Clone)]
struct ParsedMessage {
    role: String,
    parts: Vec<serde_json::Value>,
}

/// Open an `opencode.db` from raw bytes. The returned `TempDir` must outlive the
/// connection.
fn open_db(content: &[u8]) -> (Connection, TempDir) {
    assert!(
        content.starts_with(b"SQLite format 3\0"),
        "OpenCode writer output must be a SQLite database"
    );
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("opencode.db");
    std::fs::write(&path, content).expect("write db bytes");
    let conn = Connection::open(&path).expect("open opencode.db");
    (conn, dir)
}

/// Read `(session_id, directory, messages)` from an `opencode.db`.
fn read_session(content: &[u8]) -> (String, String, Vec<ParsedMessage>) {
    let (conn, _dir) = open_db(content);
    let (session_id, directory): (String, String) = conn
        .query_row(
            "SELECT id, directory FROM session ORDER BY time_created LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("session row");

    let mut msg_stmt = conn
        .prepare("SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created, id")
        .expect("prepare message read");
    let msgs: Vec<(String, String)> = msg_stmt
        .query_map([&session_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .expect("query messages")
        .map(|r| r.expect("message row"))
        .collect();

    let mut out = Vec::new();
    for (message_id, data) in msgs {
        let mv: serde_json::Value = serde_json::from_str(&data).expect("message.data JSON");
        let role = mv["role"].as_str().unwrap_or_default().to_string();
        let mut part_stmt = conn
            .prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY time_created, id")
            .expect("prepare part read");
        let parts: Vec<serde_json::Value> = part_stmt
            .query_map([&message_id], |r| r.get::<_, String>(0))
            .expect("query parts")
            .map(|r| serde_json::from_str(&r.expect("part row")).expect("part.data JSON"))
            .collect();
        out.push(ParsedMessage { role, parts });
    }
    (session_id, directory, out)
}

/// Collect every `tool` part across all messages.
fn tool_parts(messages: &[ParsedMessage]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter(|p| p["type"] == "tool")
        .cloned()
        .collect()
}

// ============================================================================
// Test Timeline Builders
// ============================================================================

/// The worktree path as opencode itself persists it.
///
/// opencode stores and internally compares a session's worktree with
/// POSIX-style forward slashes on EVERY platform — verified against a real
/// 1.17.x `opencode.db`, whose `session.directory` and `project.worktree` are
/// `C:/Users/…`. `OpenCodeSessionWriter` normalizes `\` → `/` for exactly
/// that reason (see `insert_session`): writing Windows backslashes makes a real
/// opencode binary fail to match the resumed session to the current worktree,
/// so it stalls at `init` and `--resume` reconstructs no history.
///
/// Asserting the normalized form keeps these tests pinned to opencode's real
/// on-disk contract rather than to Rust's platform-native `Path` rendering.
fn expected_session_directory(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Create a comprehensive test timeline with multiple event types.
fn create_comprehensive_opencode_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "ses_e2eTestSession001".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("main")
    .with_model("openai/gpt-4")
    .with_provider("openai");

    let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

    timeline.push_event(ObservedEvent::new(
        "evt-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you analyze this codebase.".to_string(),
            is_thinking: false,
        },
        0,
    ));
    timeline.push_event(ObservedEvent::new(
        "evt-002".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({ "command": "ls -la src/" }),
            result: ToolResult::success("total 24\n-rw-r--r-- 1 user user 1234 main.rs"),
            duration_ms: 42,
        },
        100,
    ));
    timeline.push_event(ObservedEvent::new(
        "evt-003".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "filePath": workspace_path.join("src/main.rs").to_string_lossy()
            }),
            result: ToolResult::success("fn main() {\n    println!(\"Hello!\");\n}"),
            duration_ms: 15,
        },
        200,
    ));
    timeline.push_event(ObservedEvent::new(
        "evt-004".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I've analyzed the file structure.".to_string(),
            is_thinking: false,
        },
        300,
    ));
    timeline.push_event(ObservedEvent::new(
        "evt-005".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "bash".to_string(), // lowercase to test case-insensitivity
            args: serde_json::json!({ "command": "cat /nonexistent/file.txt" }),
            result: ToolResult::error("cat: /nonexistent/file.txt: No such file or directory"),
            duration_ms: 5,
        },
        400,
    ));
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
fn create_opencode_timeline_with_thinking(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "ses_e2eThinkingTest".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("openai/gpt-4")
    .with_provider("openai");

    let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);
    timeline.push_event(ObservedEvent::new(
        "evt-thinking-1".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Let me analyze this step by step...".to_string(),
            is_thinking: true,
        },
        0,
    ));
    timeline.push_event(ObservedEvent::new(
        "evt-regular-1".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I understand what you need.".to_string(),
            is_thinking: false,
        },
        100,
    ));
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
fn create_multi_tool_opencode_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "ses_e2eMultiToolTest".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("openai/gpt-4");

    let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

    // Each Agent Harbor tool maps to an opencode native tool name.
    let tools = [
        ("Bash", "bash"),
        ("Read", "read"),
        ("Write", "write"),
        ("Edit", "edit"),
        ("Grep", "grep"),
        ("Glob", "glob"),
    ];

    for (i, (tool_name, _)) in tools.iter().enumerate() {
        timeline.push_event(ObservedEvent::new(
            format!("evt-tool-{i}"),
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
// Tests
// ============================================================================

/// Root structure: the writer emits a SQLite `opencode.db` with a `session` row
/// carrying the caller's id and directory.
#[test]
fn e2e_opencode_session_root_structure() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let writer = OpenCodeSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    assert_eq!(content.mime_type, SQLITE_MIME_TYPE);
    assert!(content.verify_checksum());

    let (session_id, directory, messages) = read_session(&content.bytes);
    assert_eq!(session_id, "ses_e2eTestSession001");
    assert_eq!(directory, expected_session_directory(temp.path()));
    assert!(!messages.is_empty(), "session should have messages");
}

/// A caller-provided opencode session ID (`ses_…`) is kept verbatim; the
/// writer replaces only IDs opencode would refuse (see the writer unit tests).
#[test]
fn e2e_opencode_session_id_format() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (session_id, _, _) = read_session(&content.bytes);
    assert_eq!(session_id, "ses_e2eTestSession001");
}

/// Message `data` carries integer millisecond timestamps under `time.created`.
#[test]
fn e2e_opencode_message_timestamp_format() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (conn, _dir) = open_db(&content.bytes);
    let data: String = conn
        .query_row(
            "SELECT data FROM message ORDER BY time_created LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("first message data");
    let mv: serde_json::Value = serde_json::from_str(&data).unwrap();
    assert!(
        mv["time"]["created"].as_i64().is_some(),
        "message.data.time.created should be an integer ms timestamp: {mv}"
    );
}

/// Message roles are the canonical user/assistant, and tool executions are
/// grouped into an assistant turn as tool parts.
#[test]
fn e2e_opencode_message_roles() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    for m in &messages {
        assert!(
            m.role == "user" || m.role == "assistant",
            "unexpected role: {}",
            m.role
        );
    }
    // The comprehensive timeline is assistant-led (no leading user message), so
    // its text + tools collapse into a single assistant message.
    assert!(messages.iter().any(|m| m.role == "assistant"));
    assert!(
        messages.iter().any(|m| !tool_parts(std::slice::from_ref(m)).is_empty()),
        "an assistant message should carry tool parts"
    );
}

/// Assistant tool parts are completed/error `tool` parts with a callID, input,
/// and output.
#[test]
fn e2e_opencode_assistant_with_tool_calls() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    let tools = tool_parts(&messages);
    assert!(!tools.is_empty(), "should have tool parts");
    let first = &tools[0];
    assert_eq!(first["tool"], "bash");
    assert!(first["callID"].as_str().is_some());
    assert_eq!(first["state"]["status"], "completed");
    assert_eq!(first["state"]["input"]["command"], "ls -la src/");
    assert!(first["state"]["output"].as_str().unwrap().contains("main.rs"));
}

/// Every `tool` part carries a self-contained completed/error state and output.
#[test]
fn e2e_opencode_tool_message_structure() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    for part in tool_parts(&messages) {
        let status = part["state"]["status"].as_str().unwrap_or_default();
        assert!(
            status == "completed" || status == "error",
            "tool state should be completed/error, got {status}"
        );
        assert!(part["state"]["output"].as_str().is_some());
    }
}

/// Each tool part references a callID; callIDs are unique across the session.
#[test]
fn e2e_opencode_tool_call_id_uniqueness() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    let mut seen: HashSet<String> = HashSet::new();
    for part in tool_parts(&messages) {
        let id = part["callID"].as_str().expect("callID").to_string();
        assert!(
            id.starts_with("call_"),
            "callID should start with call_: {id}"
        );
        assert!(seen.insert(id.clone()), "callID should be unique: {id}");
    }
}

/// Bash maps to opencode's `bash` tool (case-insensitive).
#[test]
fn e2e_opencode_bash_to_bash_mapping() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    let names: Vec<String> = tool_parts(&messages)
        .iter()
        .filter_map(|p| p["tool"].as_str().map(str::to_string))
        .collect();
    // The comprehensive timeline has "Bash", "Read", "bash": both Bash spellings
    // map to opencode's `bash`, and Read maps to `read`.
    assert_eq!(
        names.iter().filter(|n| *n == "bash").count(),
        2,
        "names: {names:?}"
    );
    assert!(names.contains(&"read".to_string()), "names: {names:?}");
}

/// Full tool-name mapping table (Agent Harbor -> opencode native tools).
#[test]
fn e2e_opencode_tool_name_mappings() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_multi_tool_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    let names: Vec<String> = tool_parts(&messages)
        .iter()
        .filter_map(|p| p["tool"].as_str().map(str::to_string))
        .collect();
    for expected in ["bash", "read", "write", "edit", "grep", "glob"] {
        assert!(
            names.contains(&expected.to_string()),
            "expected mapped tool '{expected}', got: {names:?}"
        );
    }
}

/// The session row records the workspace directory (metadata cwd).
#[test]
fn e2e_opencode_metadata_structure() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, directory, _) = read_session(&content.bytes);
    assert_eq!(directory, expected_session_directory(temp.path()));
}

/// Storage pattern points at the opencode data dir that holds `opencode.db`.
#[test]
fn e2e_opencode_storage_path_pattern() {
    init_logging();
    let writer = OpenCodeSessionWriter::new();
    let pattern = writer.storage_pattern(Path::new("/home/user/project"));
    let pattern_str = pattern.to_string_lossy().replace('\\', "/");
    assert!(
        pattern_str.ends_with(".local/share/opencode"),
        "storage pattern should end with .local/share/opencode, got: {pattern_str}"
    );
    assert_eq!(writer.file_extension(), "db");
}

/// Thinking messages are excluded from the synthesized session.
#[test]
fn e2e_opencode_thinking_messages_excluded() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_opencode_timeline_with_thinking(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    let all_text: String = messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !all_text.contains("step by step"),
        "thinking content should be excluded"
    );
    assert!(all_text.contains("I understand what you need."));
}

/// Trimming keeps only the messages up to the requested boundary.
#[test]
fn e2e_opencode_trim_session_file() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let writer = OpenCodeSessionWriter::new();
    let full = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let path = temp.path().join("opencode.db");
    std::fs::write(&path, &full.bytes).unwrap();

    let full_count = read_session(&full.bytes).2.len();
    let trimmed = writer.trim_session_file(&path, 1, &timeline).expect("trim");
    let trimmed_count = read_session(&trimmed.bytes).2.len();
    assert_eq!(trimmed_count, 1);
    assert!(trimmed_count <= full_count);
    assert!(trimmed.verify_checksum());
}

/// Trimming to more messages than exist keeps them all.
#[test]
fn e2e_opencode_trim_fewer_than_requested() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let writer = OpenCodeSessionWriter::new();
    let full = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let path = temp.path().join("opencode.db");
    std::fs::write(&path, &full.bytes).unwrap();

    let full_count = read_session(&full.bytes).2.len();
    let trimmed = writer.trim_session_file(&path, 1000, &timeline).expect("trim");
    assert_eq!(read_session(&trimmed.bytes).2.len(), full_count);
}

/// Injecting a user message appends a trailing user turn.
#[test]
fn e2e_opencode_inject_user_message() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let writer = OpenCodeSessionWriter::new();
    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let before = read_session(&content.bytes).2.len();

    writer.inject_message(&mut content, "Please continue.").expect("inject");
    assert!(content.verify_checksum());

    let (_, _, messages) = read_session(&content.bytes);
    assert_eq!(messages.len(), before + 1);
    let last = messages.last().unwrap();
    assert_eq!(last.role, "user");
    assert_eq!(last.parts[0]["text"], "Please continue.");
}

/// Injecting multiple messages appends multiple user turns in order.
#[test]
fn e2e_opencode_inject_multiple_messages() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let writer = OpenCodeSessionWriter::new();
    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let before = read_session(&content.bytes).2.len();

    writer.inject_message(&mut content, "First follow-up.").expect("inject 1");
    writer.inject_message(&mut content, "Second follow-up.").expect("inject 2");

    let (_, _, messages) = read_session(&content.bytes);
    assert_eq!(messages.len(), before + 2);
    assert_eq!(
        messages[messages.len() - 2].parts[0]["text"],
        "First follow-up."
    );
    assert_eq!(
        messages[messages.len() - 1].parts[0]["text"],
        "Second follow-up."
    );
}

/// An empty timeline yields a valid db with a session row and no messages.
#[test]
fn e2e_opencode_empty_session() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("generate empty");
    let (session_id, _, messages) = read_session(&content.bytes);
    assert_eq!(session_id, "ses_e2eTestSession001");
    assert!(messages.is_empty());
}

/// Out-of-bounds event index is rejected.
#[test]
fn e2e_opencode_out_of_bounds_error() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let err = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, 1000, &timeline.session)
        .unwrap_err();
    assert!(err.to_string().contains("out of bounds"));
}

/// Trimming a non-existent file errors.
#[test]
fn e2e_opencode_trim_nonexistent_file_error() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let result = OpenCodeSessionWriter::new().trim_session_file(
        Path::new("/nonexistent/path/opencode.db"),
        5,
        &timeline,
    );
    assert!(result.is_err());
}

/// An error tool result is recorded as an `error` tool part.
#[test]
fn e2e_opencode_error_tool_result() {
    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");
    let (_, _, messages) = read_session(&content.bytes);
    let has_error = tool_parts(&messages).iter().any(|p| {
        p["state"]["status"] == "error"
            && p["state"]["output"]
                .as_str()
                .map(|o| o.contains("No such file or directory"))
                .unwrap_or(false)
    });
    assert!(has_error, "error tool result should be preserved");
}

/// Default and Clone yield equivalent writers.
#[test]
fn e2e_opencode_session_writer_default() {
    init_logging();
    let writer = OpenCodeSessionWriter::default();
    assert_eq!(writer.file_extension(), "db");
    assert_eq!(writer.agent_type(), AgentType::OpenCode);
}

#[test]
fn e2e_opencode_session_writer_clone() {
    init_logging();
    let writer1 = OpenCodeSessionWriter::new();
    let writer2 = writer1.clone();
    assert_eq!(writer1.file_extension(), writer2.file_extension());
    assert_eq!(writer1.agent_type(), writer2.agent_type());
}

/// Write -> read through the production OpenCode read watcher (SQLite path).
/// opencode records a completed tool part as a single `ToolResult`, so the
/// comprehensive assistant turn replays as agent/tool/tool events.
#[tokio::test]
async fn e2e_opencode_round_trip_via_watcher() {
    use ah_agents::session_watchers::{
        OpenCodeSessionWatcher, SessionEntryType, SessionFileWatcher,
    };
    use tokio::time::{Duration, timeout};

    init_logging();
    let temp = TempDir::new().unwrap();
    let timeline = create_comprehensive_opencode_timeline(temp.path());
    let content = OpenCodeSessionWriter::new()
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let db_path = temp.path().join("opencode.db");
    std::fs::write(&db_path, &content.bytes).unwrap();

    let mut watcher = OpenCodeSessionWatcher::new(db_path.clone());
    let mut rx = watcher.start(false).await.expect("start watcher");

    let mut kinds = Vec::new();
    for _ in 0..8 {
        match timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(ev)) => kinds.push(ev.entry_type),
            _ => break,
        }
    }
    watcher.stop().await.expect("stop watcher");

    // At least: agent text, two tool results (bash ok + bash error), agent text.
    assert!(
        kinds.iter().any(|k| matches!(k, SessionEntryType::AgentMessage { .. })),
        "expected an AgentMessage event"
    );
    let tool_results = kinds
        .iter()
        .filter(|k| matches!(k, SessionEntryType::ToolResult { .. }))
        .count();
    assert!(
        tool_results >= 2,
        "expected >= 2 ToolResult events, got {tool_results}"
    );
    assert!(
        kinds.iter().any(|k| matches!(
            k,
            SessionEntryType::ToolResult { is_error, .. } if *is_error
        )),
        "expected an error ToolResult event"
    );
}
