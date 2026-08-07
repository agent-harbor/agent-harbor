// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Format Roundtrip Tests
//!
//! These tests verify that all session writers correctly handle the full
//! ObservedEventKind taxonomy (including the new variants: UserMessage,
//! SessionInfo, SubAgentStart, SubAgentEnd) and can perform cross-client
//! session conversion from a single ObservedEventTimeline.
//!
//! # Test Coverage
//!
//! 1. **New event type handling** - All four session writers (Claude Code, Codex,
//!    OpenCode, Goose) handle timelines containing every ObservedEventKind variant
//!    without panicking or producing invalid output.
//! 2. **Cross-client conversion** - A single timeline with Claude-style tool names
//!    can be converted to all four session formats, and the key content (user messages,
//!    tool calls, agent responses) is preserved.
//! 3. **Parse-and-regenerate roundtrip** - A Claude Code session file can be parsed
//!    back through ClaudeCodeSessionWatcher and the parsed events match the original
//!    timeline structure.

use ah_agents::claude_code::{ClaudeCodeSessionWriter, ClaudeContent, ClaudeSessionEntry};
use ah_agents::codex_session::CodexSessionWriter;
use ah_agents::goose::GooseSessionWriter;
use ah_agents::grok_session::{GrokSessionWriter, validate_grok_session_structure};
use ah_agents::opencode_session::OpenCodeSessionWriter;
use ah_core::AgentSessionWriter;
use ah_core::observed_events::{
    AgentType, FileModificationType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tracing_subscriber::{EnvFilter, FmtSubscriber};
use uuid::Uuid;

/// Durable diagnostics for session-format assertions.
///
/// Successful tests stay silent. A panic reports only the unique log path and
/// size, while the log retains the timeline, generated session data, and parsed
/// entries needed to diagnose the failure.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .expect("ACP test crate must be nested below the repository root");
        let directory = repository_root.join("target/test-logs/session-format-roundtrip");
        fs::create_dir_all(&directory).unwrap_or_else(|error| {
            panic!(
                "create session-format test log directory {}: {error}",
                directory.display()
            )
        });

        let path = directory.join(format!("{test_name}-{}.log", Uuid::new_v4()));
        let file =
            File::options()
                .create_new(true)
                .write(true)
                .open(&path)
                .unwrap_or_else(|error| {
                    panic!(
                        "create unique session-format test log {}: {error}",
                        path.display()
                    )
                });
        let mut log = Self { path, file };
        log.record(format!("test={test_name}"));
        log
    }

    fn record(&mut self, diagnostic: impl AsRef<str>) {
        writeln!(self.file, "{}", diagnostic.as_ref()).unwrap_or_else(|error| {
            panic!(
                "write session-format test log {}: {error}",
                self.path.display()
            )
        });
        self.file.flush().unwrap_or_else(|error| {
            panic!(
                "flush session-format test log {}: {error}",
                self.path.display()
            )
        });
    }

    fn failure_hint(&self) -> String {
        let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={size} bytes", self.path.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let _ = writeln!(
                io::stderr().lock(),
                "session-format roundtrip test failed; {}",
                self.failure_hint()
            );
        }
    }
}

/// Initialize tracing for tests.
fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Create a comprehensive test timeline with ALL event kinds including the new ones.
///
/// This timeline exercises every variant of ObservedEventKind:
/// - UserMessage
/// - AgentMessage (thinking=true)
/// - AgentMessage (thinking=false)
/// - ToolExecution (read_file)
/// - ToolExecution (bash)
/// - FileModification
/// - TerminalCommand
/// - SessionInfo
/// - SubAgentStart
/// - SubAgentEnd
fn create_full_taxonomy_timeline() -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "full-taxonomy-test-session".to_string(),
        PathBuf::from("/workspace/test-project"),
    )
    .with_agent_version("test-agent-1.0.0")
    .with_model("test-model-v1")
    .with_provider("test-provider")
    .with_git_branch("main");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // 1. UserMessage
    timeline.push_event(ObservedEvent::new(
        "evt-user-msg".to_string(),
        ObservedEventKind::UserMessage {
            content: "Please analyze this codebase and fix the bug in main.rs".to_string(),
        },
        0,
    ));

    // 2. AgentMessage (thinking=true)
    timeline.push_event(ObservedEvent::new(
        "evt-thinking".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I need to read main.rs first to understand the bug.".to_string(),
            is_thinking: true,
        },
        100,
    ));

    // 3. AgentMessage (thinking=false)
    timeline.push_event(ObservedEvent::new(
        "evt-agent-msg".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll start by reading the main source file.".to_string(),
            is_thinking: false,
        },
        200,
    ));

    // 4. ToolExecution (Read - a read_file style tool)
    timeline.push_event(ObservedEvent::new(
        "evt-tool-read".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "file_path": "/workspace/test-project/src/main.rs"
            }),
            result: ToolResult::success("fn main() {\n    println!(\"Hello, world!\");\n}"),
            duration_ms: 12,
        },
        300,
    ));

    // 5. ToolExecution (Bash)
    timeline.push_event(ObservedEvent::new(
        "evt-tool-bash".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({
                "command": "cargo test --no-run"
            }),
            result: ToolResult::success("Compiling test-project v0.1.0\n    Finished test"),
            duration_ms: 3500,
        },
        400,
    ));

    // 6. FileModification
    timeline.push_event(ObservedEvent::new(
        "evt-file-mod".to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from("src/main.rs"),
            modification_type: FileModificationType::Modified,
            bytes_changed: 256,
        },
        500,
    ));

    // 7. TerminalCommand
    timeline.push_event(ObservedEvent::new(
        "evt-terminal".to_string(),
        ObservedEventKind::TerminalCommand {
            command: "git".to_string(),
            args: vec!["status".to_string(), "--short".to_string()],
            exit_code: Some(0),
            stdout_bytes: 128,
            stderr_bytes: 0,
        },
        600,
    ));

    // 8. SessionInfo
    timeline.push_event(ObservedEvent::new(
        "evt-session-info".to_string(),
        ObservedEventKind::SessionInfo {
            session_id: "native-session-abc123".to_string(),
            cwd: "/workspace/test-project".to_string(),
            metadata: serde_json::json!({
                "version": "2.0.15",
                "model": "claude-3-opus",
                "git_branch": "main"
            }),
        },
        700,
    ));

    // 9. SubAgentStart
    timeline.push_event(ObservedEvent::new(
        "evt-sub-start".to_string(),
        ObservedEventKind::SubAgentStart {
            sub_agent_id: "sub-agent-001".to_string(),
            description: "Investigate test failures in test_utils.rs".to_string(),
            trigger_tool_use_id: Some("toolu_abc123def456".to_string()),
        },
        800,
    ));

    // 10. SubAgentEnd
    timeline.push_event(ObservedEvent::new(
        "evt-sub-end".to_string(),
        ObservedEventKind::SubAgentEnd {
            sub_agent_id: "sub-agent-001".to_string(),
            result: "Fixed 3 failing tests by correcting assertion logic.".to_string(),
        },
        900,
    ));

    timeline
}

/// Create a timeline with Claude Code-style tool names for cross-client testing.
fn create_claude_style_timeline() -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "cross-client-test-session".to_string(),
        PathBuf::from("/workspace/cross-client"),
    )
    .with_agent_version("claude-code-2.0.15")
    .with_model("claude-3-opus-20240229")
    .with_provider("anthropic")
    .with_git_branch("feature/cross-client");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // User message
    timeline.push_event(ObservedEvent::new(
        "cc-user".to_string(),
        ObservedEventKind::UserMessage {
            content: "Fix the bug in src/lib.rs".to_string(),
        },
        0,
    ));

    // Agent response
    timeline.push_event(ObservedEvent::new(
        "cc-agent".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll read the file and fix the issue.".to_string(),
            is_thinking: false,
        },
        100,
    ));

    // Claude-style Read tool
    timeline.push_event(ObservedEvent::new(
        "cc-read".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "file_path": "/workspace/cross-client/src/lib.rs"
            }),
            result: ToolResult::success(
                "pub fn add(a: i32, b: i32) -> i32 {\n    a - b // BUG: should be +\n}",
            ),
            duration_ms: 10,
        },
        200,
    ));

    // Claude-style Write tool
    timeline.push_event(ObservedEvent::new(
        "cc-write".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Write".to_string(),
            args: serde_json::json!({
                "file_path": "/workspace/cross-client/src/lib.rs",
                "content": "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}"
            }),
            result: ToolResult::success("File written successfully"),
            duration_ms: 8,
        },
        300,
    ));

    // Claude-style Bash tool
    timeline.push_event(ObservedEvent::new(
        "cc-bash".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({
                "command": "cargo test"
            }),
            result: ToolResult::success("test result: ok. 5 passed; 0 failed"),
            duration_ms: 2000,
        },
        400,
    ));

    // Final agent message
    timeline.push_event(ObservedEvent::new(
        "cc-final".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I fixed the bug in the add function. All tests pass now.".to_string(),
            is_thinking: false,
        },
        500,
    ));

    timeline
}

// ============================================================================
// Test 1: session_writer_handles_new_event_types
// ============================================================================

/// Verify that all session writers handle timelines containing every
/// ObservedEventKind variant without panicking or producing invalid output.
///
/// For each writer (Claude Code, Codex, OpenCode, Goose, Grok):
/// 1. Call generate_session_file with the full taxonomy timeline
/// 2. Assert it succeeds (no panic/error)
/// 3. Assert the generated content is non-empty (or at least valid)
/// 4. Parse the generated content as JSONL/JSON and verify validity
#[test]
fn session_writer_handles_new_event_types() {
    init_tracing();

    let timeline = create_full_taxonomy_timeline();

    // ---- Claude Code ----
    {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("ClaudeCodeSessionWriter should handle all event types");

        // Claude preserves UserMessage along with non-thinking AgentMessage and
        // ToolExecution events. Side-effect and lifecycle metadata events are skipped.
        let content_str = content.as_str().expect("Should be valid UTF-8");
        tracing::info!(
            "Claude Code: {} bytes, {} lines",
            content.len(),
            content_str.lines().count()
        );

        // Each line must be valid JSON
        for (i, line) in content_str.lines().enumerate() {
            let parsed: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("Claude line {} is not valid JSON: {}", i, e));
            assert!(
                parsed.is_object(),
                "Claude line {} should be a JSON object",
                i
            );
        }

        // Should have at least the non-thinking agent message and the two tool executions
        // (each tool exec produces tool_use + tool_result = 2 entries)
        let line_count = content_str.lines().count();
        assert!(
            line_count >= 3,
            "Claude should produce at least 3 entries (1 agent msg + 2 tool pairs), got {}",
            line_count
        );

        assert!(content.verify_checksum());
    }

    // ---- Codex ----
    {
        let writer = CodexSessionWriter::new("0.1.0".to_string());
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("CodexSessionWriter should handle all event types");

        let content_str = content.as_str().expect("Should be valid UTF-8");
        tracing::info!(
            "Codex: {} bytes, {} lines",
            content.len(),
            content_str.lines().count()
        );

        // Codex always has a session_meta header as line 0
        assert!(
            !content.is_empty(),
            "Codex content should not be empty (at minimum the session_meta header)"
        );

        for (i, line) in content_str.lines().enumerate() {
            let parsed: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("Codex line {} is not valid JSON: {}", i, e));
            assert!(
                parsed.is_object(),
                "Codex line {} should be a JSON object",
                i
            );
            assert!(
                parsed.get("type").is_some(),
                "Codex line {} should have a 'type' field",
                i
            );
        }

        assert!(content.verify_checksum());
    }

    // ---- OpenCode ----
    {
        let writer = OpenCodeSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("OpenCodeSessionWriter should handle all event types");

        tracing::info!("OpenCode: {} bytes", content.len());

        // OpenCode persists sessions to a SQLite `opencode.db` (all in-window
        // 1.14.x..1.17.x releases), so the writer emits SQLite bytes.
        assert_eq!(
            content.mime_type, "application/x-sqlite3",
            "OpenCode should produce application/x-sqlite3"
        );
        assert!(
            content.bytes.starts_with(b"SQLite format 3\0"),
            "OpenCode output should be a SQLite database"
        );

        assert!(content.verify_checksum());
    }

    // ---- Goose ----
    {
        let writer = GooseSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("GooseSessionWriter should handle all event types");

        tracing::info!("Goose: {} bytes", content.len());

        // Goose persists sessions to a SQLite `sessions.db` (schema v15), so the
        // writer emits SQLite bytes rather than JSONL.
        assert_eq!(
            content.mime_type, "application/x-sqlite3",
            "Goose should produce application/x-sqlite3"
        );
        assert!(
            content.bytes.starts_with(b"SQLite format 3\0"),
            "Goose output should be a SQLite database"
        );

        assert!(content.verify_checksum());
    }

    // ---- Grok ----
    {
        let writer = GrokSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("GrokSessionWriter should handle all event types");

        let content_str = content.as_str().expect("Should be valid UTF-8");
        tracing::info!(
            "Grok: {} bytes, {} lines",
            content.len(),
            content_str.lines().count()
        );

        let entries =
            GrokSessionWriter::parse_jsonl(&content.bytes).expect("Grok output should be JSONL");
        validate_grok_session_structure(&entries)
            .expect("Grok output should be structurally valid");
        assert!(
            entries.iter().any(|entry| entry.entry_type == "reasoning"),
            "Grok should preserve thinking events as reasoning entries"
        );
        assert!(content.verify_checksum());
    }

    tracing::info!("All five session writers handled the full event taxonomy successfully");
}

/// M20 verification: Grok session writer output parses back as a structurally
/// valid Grok `chat_history.jsonl` file with correlated tool calls/results.
#[test]
fn session_format_roundtrip_grok() {
    init_tracing();

    let mut timeline = create_claude_style_timeline();
    timeline.agent_type = AgentType::Grok;
    timeline.session = timeline
        .session
        .clone()
        .with_agent_version("grok-0.2.73")
        .with_model("grok-composer-2.5-fast")
        .with_provider("xai");

    let writer = GrokSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Grok writer should generate chat_history.jsonl");
    assert!(!content.is_empty(), "Grok session file should not be empty");
    assert_eq!(
        content.mime_type, "application/x-jsonlines",
        "Grok writer should emit JSONL chat history content"
    );

    let entries = GrokSessionWriter::parse_jsonl(&content.bytes).expect("Grok JSONL should parse");
    validate_grok_session_structure(&entries).expect("Grok JSONL should be structurally valid");

    assert_eq!(
        entries.first().map(|entry| entry.entry_type.as_str()),
        Some("system"),
        "Grok chat history must start with the system prompt"
    );
    assert!(
        entries.iter().any(|entry| entry.entry_type == "user"),
        "Grok chat history should preserve user prompts"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.entry_type == "assistant" && entry.content.is_some()),
        "Grok chat history should preserve assistant text"
    );

    let tool_call_ids: Vec<_> = entries
        .iter()
        .filter_map(|entry| entry.tool_calls.as_ref())
        .flatten()
        .map(|call| call.id.as_str())
        .collect();
    assert!(
        !tool_call_ids.is_empty(),
        "Grok chat history should contain assistant tool calls"
    );
    for tool_call_id in tool_call_ids {
        assert!(
            entries.iter().any(|entry| entry.tool_call_id.as_deref() == Some(tool_call_id)),
            "Grok tool call {tool_call_id} should have a matching tool_result"
        );
    }

    assert!(content.verify_checksum());
}

// ============================================================================
// Test 2: cross_client_session_conversion
// ============================================================================

/// Build a timeline with Claude-style tool names and verify that all four
/// session writers produce valid output preserving key content.
#[test]
fn cross_client_session_conversion() {
    init_tracing();

    let timeline = create_claude_style_timeline();

    // ---- Generate as Claude Code ----
    let claude_writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let claude_content = claude_writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Claude Code writer should succeed");

    let claude_str = claude_content.as_str().expect("Claude content should be UTF-8");
    assert!(
        !claude_content.is_empty(),
        "Claude output should not be empty"
    );

    // Verify JSONL validity
    for (i, line) in claude_str.lines().enumerate() {
        let _: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("Claude JSONL line {} invalid: {}", i, e));
    }

    // Verify key content is preserved: tool names and agent messages
    assert!(
        claude_str.contains("Read"),
        "Claude output should contain Read tool name"
    );
    assert!(
        claude_str.contains("Write"),
        "Claude output should contain Write tool name"
    );
    assert!(
        claude_str.contains("Bash"),
        "Claude output should contain Bash tool name"
    );
    assert!(
        claude_str.contains("I fixed the bug"),
        "Claude output should contain final agent message"
    );

    // ---- Generate as Codex ----
    let codex_writer = CodexSessionWriter::new("0.1.0".to_string());
    let codex_content = codex_writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Codex writer should succeed");

    let codex_str = codex_content.as_str().expect("Codex content should be UTF-8");
    assert!(
        !codex_content.is_empty(),
        "Codex output should not be empty"
    );

    // Verify JSONL validity
    for (i, line) in codex_str.lines().enumerate() {
        let _: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("Codex JSONL line {} invalid: {}", i, e));
    }

    // Codex maps Bash -> local_shell_call, non-Bash -> function_call
    assert!(
        codex_str.contains("local_shell_call"),
        "Codex output should contain local_shell_call for Bash tool"
    );
    // Read and Write should appear as function_call items
    assert!(
        codex_str.contains("function_call"),
        "Codex output should contain function_call for Read/Write tools"
    );
    assert!(
        codex_str.contains("I fixed the bug"),
        "Codex output should contain final agent message"
    );

    // ---- Generate as OpenCode ----
    let opencode_writer = OpenCodeSessionWriter::new();
    let opencode_content = opencode_writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("OpenCode writer should succeed");

    assert!(
        !opencode_content.is_empty(),
        "OpenCode output should not be empty"
    );

    // OpenCode persists to a SQLite `opencode.db`; text is stored inline in the
    // message/part `data` columns, so preserved content is visible in the bytes.
    assert!(
        opencode_content.bytes.starts_with(b"SQLite format 3\0"),
        "OpenCode output should be a SQLite database"
    );
    let opencode_lossy = String::from_utf8_lossy(&opencode_content.bytes);
    assert!(
        opencode_lossy.contains("I fixed the bug") || opencode_lossy.contains("fixed the bug"),
        "OpenCode output should contain agent message content"
    );

    // ---- Generate as Goose ----
    let goose_writer = GooseSessionWriter::new();
    let goose_content = goose_writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Goose writer should succeed");

    assert!(
        !goose_content.is_empty(),
        "Goose output should not be empty"
    );

    // Goose persists to a SQLite `sessions.db`; text is stored inline in the
    // `content_json` column, so preserved content is visible in the bytes.
    assert!(
        goose_content.bytes.starts_with(b"SQLite format 3\0"),
        "Goose output should be a SQLite database"
    );
    let goose_lossy = String::from_utf8_lossy(&goose_content.bytes);
    assert!(
        goose_lossy.contains("I fixed the bug") || goose_lossy.contains("fixed the bug"),
        "Goose output should contain agent message content"
    );

    tracing::info!(
        "Cross-client conversion complete: Claude={} bytes, Codex={} bytes, OpenCode={} bytes, Goose={} bytes",
        claude_content.len(),
        codex_content.len(),
        opencode_content.len(),
        goose_content.len()
    );

    // ---- Generate as Grok ----
    let grok_writer = GrokSessionWriter::new();
    let grok_content = grok_writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Grok writer should succeed");

    let grok_str = grok_content.as_str().expect("Grok content should be UTF-8");
    assert!(!grok_content.is_empty(), "Grok output should not be empty");

    let grok_entries =
        GrokSessionWriter::parse_jsonl(&grok_content.bytes).expect("Grok JSONL should parse");
    validate_grok_session_structure(&grok_entries).expect("Grok JSONL should be valid");
    assert!(
        grok_str.contains("Read"),
        "Grok output should contain Read tool name"
    );
    assert!(
        grok_str.contains("Write"),
        "Grok output should contain Write tool name"
    );
    assert!(
        grok_str.contains("Bash"),
        "Grok output should preserve Bash tool name from cross-client timeline"
    );
    assert!(
        grok_str.contains("I fixed the bug"),
        "Grok output should contain final agent message"
    );

    tracing::info!(
        "Grok cross-client conversion complete: {} bytes",
        grok_content.len()
    );
}

// ============================================================================
// Test 3: session_roundtrip_parse_and_regenerate
// ============================================================================

/// Build a timeline, generate a Claude Code session file, parse it back using
/// ClaudeCodeSessionWatcher's parse logic, and verify that the parsed events
/// match the original timeline structure.
///
/// This tests the full roundtrip:
///   ObservedEventTimeline -> session file -> parsed entries -> verify match
#[test]
fn session_roundtrip_parse_and_regenerate() {
    init_tracing();
    let mut test_log = TestLog::new("session_roundtrip_parse_and_regenerate");

    // Build a timeline with events that Claude Code actually serializes
    // (it preserves user messages but skips thinking, FileModification,
    // TerminalCommand, SessionInfo, SubAgentStart, and SubAgentEnd events).
    let metadata = SessionMetadata::new(
        "roundtrip-test-session".to_string(),
        PathBuf::from("/workspace/roundtrip"),
    )
    .with_agent_version("2.0.15")
    .with_model("claude-3-opus-20240229")
    .with_git_branch("main");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Event 1: Agent message (non-thinking) -> produces 1 assistant entry
    timeline.push_event(ObservedEvent::new(
        "rt-agent-1".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I will read the file for you.".to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Event 2: Tool execution (Read) -> produces 2 entries (tool_use + tool_result)
    timeline.push_event(ObservedEvent::new(
        "rt-tool-read".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({"file_path": "/workspace/roundtrip/src/main.rs"}),
            result: ToolResult::success("fn main() { println!(\"hello\"); }"),
            duration_ms: 10,
        },
        100,
    ));

    // Event 3: Agent message (non-thinking) -> produces 1 assistant entry
    timeline.push_event(ObservedEvent::new(
        "rt-agent-2".to_string(),
        ObservedEventKind::AgentMessage {
            content: "The file contains a simple hello world program.".to_string(),
            is_thinking: false,
        },
        200,
    ));

    // Event 4: Tool execution (Bash) -> produces 2 entries (tool_use + tool_result)
    timeline.push_event(ObservedEvent::new(
        "rt-tool-bash".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({"command": "cargo test"}),
            result: ToolResult::success("test result: ok. 1 passed"),
            duration_ms: 1500,
        },
        300,
    ));

    // Event 5: Thinking message -> skipped by Claude writer
    timeline.push_event(ObservedEvent::new(
        "rt-thinking".to_string(),
        ObservedEventKind::AgentMessage {
            content: "All tests pass, I should report this.".to_string(),
            is_thinking: true,
        },
        400,
    ));

    // Event 6: UserMessage is serialized; lifecycle metadata events are skipped.
    timeline.push_event(ObservedEvent::new(
        "rt-user-msg".to_string(),
        ObservedEventKind::UserMessage {
            content: "Thanks!".to_string(),
        },
        500,
    ));

    timeline.push_event(ObservedEvent::new(
        "rt-session-info".to_string(),
        ObservedEventKind::SessionInfo {
            session_id: "native-123".to_string(),
            cwd: "/workspace/roundtrip".to_string(),
            metadata: serde_json::json!({"version": "2.0.15"}),
        },
        600,
    ));

    timeline.push_event(ObservedEvent::new(
        "rt-sub-start".to_string(),
        ObservedEventKind::SubAgentStart {
            sub_agent_id: "sub-001".to_string(),
            description: "Check test coverage".to_string(),
            trigger_tool_use_id: None,
        },
        700,
    ));

    timeline.push_event(ObservedEvent::new(
        "rt-sub-end".to_string(),
        ObservedEventKind::SubAgentEnd {
            sub_agent_id: "sub-001".to_string(),
            result: "Coverage is 85%".to_string(),
        },
        800,
    ));

    // Event 7: Final agent message -> produces 1 assistant entry
    timeline.push_event(ObservedEvent::new(
        "rt-agent-final".to_string(),
        ObservedEventKind::AgentMessage {
            content: "All tests pass. The program works correctly.".to_string(),
            is_thinking: false,
        },
        900,
    ));

    test_log.record(format!("timeline={timeline:#?}"));

    // Step 1: Generate Claude Code session file
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .unwrap_or_else(|error| {
            test_log.record(format!("claude_generation_error={error:?}"));
            panic!(
                "Failed to generate Claude Code session file; {}",
                test_log.failure_hint()
            )
        });

    assert!(!content.is_empty());
    assert!(content.verify_checksum());

    let content_str = content.as_str().expect("Content should be valid UTF-8");
    test_log.record(format!("claude_jsonl:\n{content_str}"));
    let lines: Vec<&str> = content_str.lines().collect();

    // Claude writer should produce:
    // - 1 assistant entry for rt-agent-1
    // - 2 entries for rt-tool-read (tool_use + tool_result)
    // - 1 assistant entry for rt-agent-2
    // - 2 entries for rt-tool-bash (tool_use + tool_result)
    // - 0 for thinking message (skipped)
    // - 1 user entry for UserMessage
    // - 0 for SessionInfo (skipped)
    // - 0 for SubAgentStart (skipped)
    // - 0 for SubAgentEnd (skipped)
    // - 1 assistant entry for rt-agent-final
    // Total: 8 entries
    assert_eq!(
        lines.len(),
        8,
        "Claude writer should produce 8 entries (3 agent + 1 user + 2*2 tool), got {}; {}",
        lines.len(),
        test_log.failure_hint()
    );

    // Step 2: Parse each line and verify structure
    // Use the ClaudeSessionEntry type directly (same as the watcher uses)
    let mut parsed_entries: Vec<ClaudeSessionEntry> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let entry: ClaudeSessionEntry = serde_json::from_str(line).unwrap_or_else(|error| {
            panic!(
                "Failed to parse entry at line {i}: {error}; {}",
                test_log.failure_hint()
            )
        });
        parsed_entries.push(entry);
    }
    test_log.record(format!("parsed_entries={parsed_entries:#?}"));

    // Step 3: Verify parsed entries match original timeline structure

    // Entry 0: assistant message "I will read the file for you."
    assert_eq!(parsed_entries[0].entry_type, "assistant");
    assert_eq!(parsed_entries[0].message.role, "assistant");

    // Entry 1: tool_use for "Read"
    assert_eq!(parsed_entries[1].entry_type, "assistant");
    if let ah_agents::claude_code::ClaudeContent::Blocks(blocks) =
        &parsed_entries[1].message.content
    {
        match &blocks[0] {
            ah_agents::claude_code::ClaudeContentBlock::ToolUse { name, .. } => {
                assert_eq!(name, "Read", "Tool name should be Read");
            }
            other => panic!("Expected ToolUse block, got {:?}", other),
        }
    } else {
        panic!("Expected Blocks content for tool_use entry");
    }

    // Entry 2: tool_result for "Read"
    assert_eq!(parsed_entries[2].entry_type, "user");
    if let ah_agents::claude_code::ClaudeContent::Blocks(blocks) =
        &parsed_entries[2].message.content
    {
        match &blocks[0] {
            ah_agents::claude_code::ClaudeContentBlock::ToolResult {
                content, is_error, ..
            } => {
                assert!(!is_error, "Read result should not be an error");
                assert!(
                    content.contains("fn main()"),
                    "Tool result should contain file content"
                );
            }
            other => panic!("Expected ToolResult block, got {:?}", other),
        }
    } else {
        panic!("Expected Blocks content for tool_result entry");
    }

    // Entry 3: assistant message "The file contains..."
    assert_eq!(parsed_entries[3].entry_type, "assistant");

    // Entry 4: tool_use for "Bash"
    assert_eq!(parsed_entries[4].entry_type, "assistant");
    if let ah_agents::claude_code::ClaudeContent::Blocks(blocks) =
        &parsed_entries[4].message.content
    {
        match &blocks[0] {
            ah_agents::claude_code::ClaudeContentBlock::ToolUse { name, .. } => {
                assert_eq!(name, "Bash", "Tool name should be Bash");
            }
            other => panic!("Expected ToolUse block, got {:?}", other),
        }
    } else {
        panic!("Expected Blocks content for tool_use entry");
    }

    // Entry 5: tool_result for "Bash"
    assert_eq!(parsed_entries[5].entry_type, "user");

    // Entry 6: the observed UserMessage is a plain Claude user entry threaded
    // after the Bash result and before the final assistant response.
    let user_entry = &parsed_entries[6];
    assert_eq!(user_entry.entry_type, "user");
    assert_eq!(user_entry.message.role, "user");
    assert_eq!(
        user_entry.message.content,
        ClaudeContent::Text("Thanks!".to_string())
    );
    assert_eq!(
        user_entry.parent_uuid,
        Some(parsed_entries[5].uuid.clone()),
        "UserMessage parentUuid should point to the preceding Bash result"
    );

    // Entry 7: final assistant message "All tests pass..." follows the user entry.
    assert_eq!(parsed_entries[7].entry_type, "assistant");
    assert_eq!(
        parsed_entries[7].parent_uuid,
        Some(user_entry.uuid.clone()),
        "Final assistant parentUuid should point to the serialized UserMessage"
    );

    // Verify UUID threading: each entry's parentUuid should point to the previous entry
    assert!(
        parsed_entries[0].parent_uuid.is_none(),
        "First entry should have no parent UUID"
    );
    for i in 1..parsed_entries.len() {
        assert_eq!(
            parsed_entries[i].parent_uuid,
            Some(parsed_entries[i - 1].uuid.clone()),
            "Entry {} parentUuid should point to entry {}",
            i,
            i - 1
        );
    }

    // Verify session metadata is consistent across all entries
    for entry in &parsed_entries {
        assert_eq!(entry.session_id, "roundtrip-test-session");
        assert_eq!(entry.cwd, "/workspace/roundtrip");
        assert_eq!(entry.version, "2.0.15");
        assert_eq!(entry.git_branch, Some("main".to_string()));
    }

    test_log.record(format!(
        "status=passed timeline_events={} claude_entries={}",
        timeline.len(),
        parsed_entries.len()
    ));
}

// ============================================================================
// Test 4: new event types produce valid output
// ============================================================================

/// Verify that a timeline containing ONLY the new event types (UserMessage,
/// SessionInfo, SubAgentStart, SubAgentEnd) produces valid output from each
/// writer. Claude Code and Grok preserve the user message while metadata-only
/// variants may be omitted.
///
/// This ensures writers don't panic or return errors on the new variants even
/// when there are no "traditional" agent or tool events to serialize.
#[test]
fn new_event_types_only_produce_valid_output() {
    init_tracing();
    let mut test_log = TestLog::new("new_event_types_only_produce_valid_output");

    let metadata = SessionMetadata::new(
        "new-events-only-session".to_string(),
        PathBuf::from("/workspace/new-events"),
    )
    .with_git_branch("main");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    timeline.push_event(ObservedEvent::new(
        "only-user-msg".to_string(),
        ObservedEventKind::UserMessage {
            content: "Hello agent".to_string(),
        },
        0,
    ));

    timeline.push_event(ObservedEvent::new(
        "only-session-info".to_string(),
        ObservedEventKind::SessionInfo {
            session_id: "sess-xyz".to_string(),
            cwd: "/workspace".to_string(),
            metadata: serde_json::json!({"version": "1.0"}),
        },
        100,
    ));

    timeline.push_event(ObservedEvent::new(
        "only-sub-start".to_string(),
        ObservedEventKind::SubAgentStart {
            sub_agent_id: "sub-999".to_string(),
            description: "A sub-task".to_string(),
            trigger_tool_use_id: None,
        },
        200,
    ));

    timeline.push_event(ObservedEvent::new(
        "only-sub-end".to_string(),
        ObservedEventKind::SubAgentEnd {
            sub_agent_id: "sub-999".to_string(),
            result: "Done".to_string(),
        },
        300,
    ));

    test_log.record(format!("timeline={timeline:#?}"));

    // Claude Code preserves UserMessage as the only entry and omits the
    // lifecycle metadata variants.
    let claude_writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let claude_content = claude_writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .unwrap_or_else(|error| {
            test_log.record(format!("claude_generation_error={error:?}"));
            panic!(
                "Claude writer should not error on new-only events; {}",
                test_log.failure_hint()
            )
        });
    assert!(claude_content.verify_checksum());
    let claude_jsonl =
        claude_content.as_str().expect("Claude new-only content should be valid UTF-8");
    test_log.record(format!("claude_jsonl:\n{claude_jsonl}"));
    let claude_lines: Vec<_> = claude_jsonl.lines().collect();
    assert_eq!(
        claude_lines.len(),
        1,
        "Claude should serialize exactly the UserMessage; {}",
        test_log.failure_hint()
    );
    let claude_user: ClaudeSessionEntry =
        serde_json::from_str(claude_lines[0]).unwrap_or_else(|error| {
            panic!(
                "Claude UserMessage entry should be valid JSON: {error}; {}",
                test_log.failure_hint()
            )
        });
    test_log.record(format!("claude_user_entry={claude_user:#?}"));
    assert_eq!(claude_user.entry_type, "user");
    assert_eq!(claude_user.message.role, "user");
    assert_eq!(
        claude_user.message.content,
        ClaudeContent::Text("Hello agent".to_string())
    );
    assert!(
        claude_user.parent_uuid.is_none(),
        "The only Claude entry should begin a new UUID thread"
    );

    // Codex: should produce at least the session_meta header
    let codex_writer = CodexSessionWriter::new("0.1.0".to_string());
    let codex_result =
        codex_writer.generate_session_file(&timeline, timeline.len(), &timeline.session);
    test_log.record(format!("codex_result={codex_result:#?}"));
    assert!(
        codex_result.is_ok(),
        "Codex writer should not error on new-only events"
    );

    // OpenCode: should succeed
    let opencode_writer = OpenCodeSessionWriter::new();
    let opencode_result =
        opencode_writer.generate_session_file(&timeline, timeline.len(), &timeline.session);
    test_log.record(format!("opencode_result={opencode_result:#?}"));
    assert!(
        opencode_result.is_ok(),
        "OpenCode writer should not error on new-only events"
    );

    // Goose: should succeed
    let goose_writer = GooseSessionWriter::new();
    let goose_result =
        goose_writer.generate_session_file(&timeline, timeline.len(), &timeline.session);
    test_log.record(format!("goose_result={goose_result:#?}"));
    assert!(
        goose_result.is_ok(),
        "Goose writer should not error on new-only events"
    );

    // Grok: should succeed and preserve user messages while skipping metadata-only variants
    let grok_writer = GrokSessionWriter::new();
    let grok_result =
        grok_writer.generate_session_file(&timeline, timeline.len(), &timeline.session);
    test_log.record(format!("grok_result={grok_result:#?}"));
    assert!(
        grok_result.is_ok(),
        "Grok writer should not error on new-only events"
    );
    let grok_content = grok_result.unwrap();
    let grok_entries =
        GrokSessionWriter::parse_jsonl(&grok_content.bytes).expect("Grok new-only JSONL parses");
    test_log.record(format!("grok_entries={grok_entries:#?}"));
    validate_grok_session_structure(&grok_entries).expect("Grok new-only JSONL is valid");
    assert!(
        grok_entries.iter().any(|entry| entry.entry_type == "user"),
        "Grok should preserve UserMessage entries"
    );

    test_log.record("status=passed");
}
