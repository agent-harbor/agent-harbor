// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests: Session File Monitoring (M8)
//!
//! This module tests the session file watcher capabilities for monitoring
//! agent native session files. The tests verify that:
//!
//! 1. Session file watchers detect writes to JSONL files
//! 2. Incremental parsing correctly handles partial and batched writes
//! 3. Agent type inference from file paths works correctly
//! 4. Session events are properly converted to SessionFileEvent types
//!
//! # Session File Locations
//!
//! | Agent | Session File Pattern |
//! |-------+----------------------|
//! | Claude Code | `~/.claude/projects/<encoded-path>/<session-id>.jsonl` |
//! | Codex | `~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl` |
//! | Goose | `~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl` |
//!
//! # Testing Strategy
//!
//! These tests use synthetic session files to verify the watching and parsing
//! logic without requiring actual agent binaries:
//!
//! 1. **Unit Tests**: Test incremental parsing and agent type inference
//! 2. **Integration Tests**: Test file watching with simulated writes
//! 3. **E2E Tests**: Test complete pipeline with scenario files (when available)

use std::time::Duration;

use ah_agents::session_watchers::{
    ClaudeCodeSessionWatcher, CodexSessionWatcher, GooseSessionWatcher, IncrementalJsonlParser,
    OpenCodeSessionWatcher, SessionEntryType, SessionFileWatcher, content_hash,
    infer_agent_type_from_path,
};
use ah_core::observed_events::AgentType;

use native_tui_mode::init_test_tracing;
use tempfile::TempDir;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tracing::info;
use uuid::Uuid;

// ============================================================================
// Test Helpers: Session Entry Generators
// ============================================================================

/// Generate a Claude Code user message entry.
fn claude_user_message(content: &str, parent_uuid: Option<&str>) -> String {
    let parent_json = match parent_uuid {
        Some(uuid) => format!("\"{}\"", uuid),
        None => "null".to_string(),
    };
    let uuid = Uuid::new_v4().to_string();
    format!(
        r#"{{"parentUuid":{},"isSidechain":false,"userType":"external","cwd":"/workspace","sessionId":"test-session","version":"2.0.15","type":"user","message":{{"role":"user","content":"{}"}},"uuid":"{}","timestamp":"2025-01-15T12:00:00.000Z"}}"#,
        parent_json, content, uuid
    )
}

/// Generate a Claude Code assistant message entry.
fn claude_assistant_message(content: &str, parent_uuid: &str) -> String {
    let uuid = Uuid::new_v4().to_string();
    format!(
        r#"{{"parentUuid":"{}","isSidechain":false,"userType":"external","cwd":"/workspace","sessionId":"test-session","version":"2.0.15","type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{}"}}],"id":"msg_123","type":"message"}},"uuid":"{}","timestamp":"2025-01-15T12:00:01.000Z"}}"#,
        parent_uuid, content, uuid
    )
}

/// Generate a Claude Code tool use entry.
fn claude_tool_use(tool_name: &str, tool_id: &str, parent_uuid: &str) -> String {
    let uuid = Uuid::new_v4().to_string();
    format!(
        r#"{{"parentUuid":"{}","isSidechain":false,"userType":"external","cwd":"/workspace","sessionId":"test-session","version":"2.0.15","type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{}","name":"{}","input":{{"path":"test.txt"}}}}],"id":"msg_456","type":"message"}},"uuid":"{}","timestamp":"2025-01-15T12:00:02.000Z"}}"#,
        parent_uuid, tool_id, tool_name, uuid
    )
}

/// The `uuid` a generated Claude fixture entry carries, so the next entry can
/// be threaded onto it.
///
/// A real Claude transcript is a `parentUuid` chain, and the watcher's
/// `ParentChainGate` holds a record whose parent it has never seen (that is
/// how it restores causal order when Claude flushes a turn's batches out of
/// order), so a fixture with invented parents is not a transcript it can
/// order.
fn claude_entry_uuid(json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(json).expect("fixture entry is JSON")["uuid"]
        .as_str()
        .expect("fixture entry carries a uuid")
        .to_string()
}

/// Generate a Codex session_meta header.
fn codex_session_meta() -> String {
    r#"{"timestamp":"2025-01-15T12:00:00.000Z","type":"session_meta","payload":{"meta":{"id":"test-session-001","timestamp":"2025-01-15T12:00:00.000Z","cwd":"/workspace","originator":"codex-cli","cli_version":"0.1.0"},"git":{"branch":"main"}}}"#.to_string()
}

/// Generate a Codex message entry.
fn codex_message(role: &str, content: &str) -> String {
    format!(
        r#"{{"timestamp":"2025-01-15T12:00:01.000Z","type":"message","payload":{{"role":"{}","content":[{{"type":"text","text":"{}"}}]}}}}"#,
        role, content
    )
}

/// Generate a Codex local_shell_call entry.
fn codex_shell_call(command: &str, output: &str) -> String {
    format!(
        r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_abc123","status":"completed","action":{{"command":"{}","cwd":"/workspace"}},"output":"{}"}}}}"#,
        command, output
    )
}

/// Generate a Goose header.
fn goose_header(session_id: &str) -> String {
    format!(
        r#"{{"working_dir":"/workspace","description":"Test session","message_count":0,"total_tokens":0,"model":"claude-3-5-sonnet","provider":"anthropic","session_id":"{}","created":1705320000.0}}"#,
        session_id
    )
}

/// Generate a Goose user message.
fn goose_user_message(content: &str) -> String {
    format!(
        r#"{{"role":"user","content":[{{"type":"text","text":"{}"}}],"created":1705320001.0}}"#,
        content
    )
}

/// Generate a Goose assistant message.
fn goose_assistant_message(content: &str) -> String {
    format!(
        r#"{{"role":"assistant","content":[{{"type":"text","text":"{}"}}],"created":1705320002.0}}"#,
        content
    )
}

// ============================================================================
// Test Helpers: OpenCode Session Generators
// ============================================================================

/// Generate a complete OpenCode session JSON.
///
/// OpenCode uses a single JSON object (not JSONL) that contains the entire session.
fn opencode_session(messages: Vec<String>) -> String {
    format!(
        r#"{{
  "session_id": "test-session-001",
  "created_at": "2025-01-15T12:00:00.000Z",
  "updated_at": "2025-01-15T12:30:00.000Z",
  "model": "openai/gpt-4",
  "messages": [{}],
  "metadata": {{"cwd": "/workspace", "agent": "default", "provider": "openai"}}
}}"#,
        messages.join(",")
    )
}

/// Generate an OpenCode user message.
fn opencode_user_message(content: &str) -> String {
    format!(
        r#"{{"role":"user","content":"{}","timestamp":"2025-01-15T12:00:00.000Z"}}"#,
        content
    )
}

/// Generate an OpenCode assistant message.
fn opencode_assistant_message(content: &str) -> String {
    format!(
        r#"{{"role":"assistant","content":"{}","timestamp":"2025-01-15T12:00:01.000Z"}}"#,
        content
    )
}

/// Generate an OpenCode assistant message with tool call.
fn opencode_tool_call_message(tool_name: &str, call_id: &str) -> String {
    format!(
        r#"{{"role":"assistant","timestamp":"2025-01-15T12:00:02.000Z","tool_calls":[{{"id":"{}","type":"function","function":{{"name":"{}","arguments":"{{\"command\":\"ls -la\"}}"}}}}]}}"#,
        call_id, tool_name
    )
}

/// Generate an OpenCode tool result message.
fn opencode_tool_result_message(call_id: &str, content: &str) -> String {
    // Escape newlines and other special characters for JSON
    let escaped_content = content.replace('\n', "\\n").replace('"', "\\\"");
    format!(
        r#"{{"role":"tool","tool_call_id":"{}","content":"{}"}}"#,
        call_id, escaped_content
    )
}

// ============================================================================
// Unit Tests: Agent Type Inference from File Path
// ============================================================================

/// Test that agent type inference correctly identifies Claude Code session files.
#[test]
fn test_session_file_agent_type_inference_claude_code() {
    init_test_tracing();

    let test_cases = [
        (
            "/home/user/.claude/projects/-home-user-project/abc123.jsonl",
            AgentType::ClaudeCode,
        ),
        (
            "/Users/dev/.claude/projects/-Users-dev-code/session.jsonl",
            AgentType::ClaudeCode,
        ),
        ("~/.claude/projects/-tmp/test.jsonl", AgentType::ClaudeCode),
    ];

    for (path, expected) in &test_cases {
        let result = infer_agent_type_from_path(std::path::Path::new(path));
        assert_eq!(
            result, *expected,
            "Agent type inference failed for path: {}",
            path
        );
    }

    info!("test_session_file_agent_type_inference_claude_code: PASSED");
}

/// Test that agent type inference correctly identifies Codex session files.
#[test]
fn test_session_file_agent_type_inference_codex() {
    init_test_tracing();

    let test_cases = [
        (
            "/home/user/.codex/sessions/2025/01/15/session-id.rollout.jsonl",
            AgentType::Codex,
        ),
        (
            "/Users/dev/.codex/sessions/2024/12/01/abc.rollout.jsonl",
            AgentType::Codex,
        ),
    ];

    for (path, expected) in &test_cases {
        let result = infer_agent_type_from_path(std::path::Path::new(path));
        assert_eq!(
            result, *expected,
            "Agent type inference failed for path: {}",
            path
        );
    }

    info!("test_session_file_agent_type_inference_codex: PASSED");
}

/// Test that agent type inference correctly identifies Goose session files.
#[test]
fn test_session_file_agent_type_inference_goose() {
    init_test_tracing();

    let test_cases = [
        (
            "/home/user/.local/share/goose/sessions/20250115_143022.jsonl",
            AgentType::Goose,
        ),
        (
            "/Users/dev/.local/share/goose/sessions/20241201_090000.jsonl",
            AgentType::Goose,
        ),
    ];

    for (path, expected) in &test_cases {
        let result = infer_agent_type_from_path(std::path::Path::new(path));
        assert_eq!(
            result, *expected,
            "Agent type inference failed for path: {}",
            path
        );
    }

    info!("test_session_file_agent_type_inference_goose: PASSED");
}

/// Test that agent type inference returns Unknown for unrecognized paths.
#[test]
fn test_session_file_agent_type_inference_unknown() {
    init_test_tracing();

    let unknown_paths = [
        "/tmp/random.jsonl",
        "/home/user/documents/notes.json",
        "/var/log/agent.log",
        "relative/path.jsonl",
    ];

    for path in &unknown_paths {
        let result = infer_agent_type_from_path(std::path::Path::new(path));
        assert!(
            matches!(result, AgentType::Unknown(_)),
            "Expected Unknown for path: {}, got {:?}",
            path,
            result
        );
    }

    info!("test_session_file_agent_type_inference_unknown: PASSED");
}

// ============================================================================
// Unit Tests: Incremental JSONL Parsing
// ============================================================================

/// Test incremental parsing of complete JSONL lines.
#[test]
fn test_session_file_incremental_parsing_complete_lines() {
    init_test_tracing();

    let mut parser = IncrementalJsonlParser::new(0);

    let content =
        b"{\"type\":\"message\",\"content\":\"hello\"}\n{\"type\":\"message\",\"content\":\"world\"}\n";
    let results = parser.parse_new_content(content);

    assert_eq!(results.len(), 2, "Should parse 2 complete lines");
    assert_eq!(results[0].0, 0, "First line should start at offset 0");
    assert!(results[0].1.contains("hello"));
    assert!(results[1].1.contains("world"));
    assert_eq!(parser.offset(), content.len() as u64);

    info!("test_session_file_incremental_parsing_complete_lines: PASSED");
}

/// Test incremental parsing handles partial (buffered) writes correctly.
#[test]
fn test_session_file_buffered_writes() {
    init_test_tracing();

    let mut parser = IncrementalJsonlParser::new(0);

    // First chunk: incomplete line
    let chunk1 = b"{\"type\":\"messa";
    let results1 = parser.parse_new_content(chunk1);
    assert!(
        results1.is_empty(),
        "Incomplete line should not yield results"
    );
    assert!(
        parser.has_partial_line(),
        "Should have partial line buffered"
    );

    // Second chunk: completes the line
    let chunk2 = b"ge\",\"content\":\"hello\"}\n";
    let results2 = parser.parse_new_content(chunk2);
    assert_eq!(results2.len(), 1, "Should yield one complete line");
    assert!(
        results2[0].1.contains("hello"),
        "Content should contain hello"
    );
    assert!(!parser.has_partial_line(), "Should have no partial line");

    info!("test_session_file_buffered_writes: PASSED");
}

/// Test incremental parsing handles multiple lines in a single write (batched).
#[test]
fn test_session_file_batched_writes() {
    init_test_tracing();

    let mut parser = IncrementalJsonlParser::new(0);

    // Multiple lines written at once
    let content = b"{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n{\"d\":4}\n{\"e\":5}\n";
    let results = parser.parse_new_content(content);

    assert_eq!(results.len(), 5, "Should parse all 5 lines");

    // Verify all entries are present
    let contents: Vec<&str> = results.iter().map(|(_, s)| s.as_str()).collect();
    assert!(contents.iter().any(|s| s.contains("\"a\"")));
    assert!(contents.iter().any(|s| s.contains("\"e\"")));

    info!("test_session_file_batched_writes: PASSED");
}

/// Test incremental parsing skips empty lines.
#[test]
fn test_session_file_incremental_parsing_empty_lines() {
    init_test_tracing();

    let mut parser = IncrementalJsonlParser::new(0);

    let content = b"\n{\"type\":\"message\"}\n\n\n{\"type\":\"result\"}\n";
    let results = parser.parse_new_content(content);

    // Should only return non-empty lines
    assert_eq!(results.len(), 2, "Should parse only non-empty lines");

    info!("test_session_file_incremental_parsing_empty_lines: PASSED");
}

// ============================================================================
// Unit Tests: Content Hash for Deduplication
// ============================================================================

/// Test content hash produces consistent results.
#[test]
fn test_content_hash_consistency() {
    init_test_tracing();

    let hash1 = content_hash("Hello, world!");
    let hash2 = content_hash("Hello, world!");
    assert_eq!(hash1, hash2, "Same content should produce same hash");

    info!("test_content_hash_consistency: PASSED");
}

/// Test content hash normalizes whitespace.
#[test]
fn test_content_hash_whitespace_normalization() {
    init_test_tracing();

    let hash1 = content_hash("Hello,  world!");
    let hash2 = content_hash("Hello, world!");
    let hash3 = content_hash("  Hello,   world!  ");

    // All should normalize to the same hash
    assert_eq!(hash1, hash2, "Multiple spaces should be normalized");
    assert_eq!(
        hash2, hash3,
        "Leading/trailing whitespace should be normalized"
    );

    info!("test_content_hash_whitespace_normalization: PASSED");
}

/// Test content hash differentiates different content.
#[test]
fn test_content_hash_different_content() {
    init_test_tracing();

    let hash1 = content_hash("Hello, world!");
    let hash2 = content_hash("Goodbye, world!");
    assert_ne!(
        hash1, hash2,
        "Different content should produce different hashes"
    );

    info!("test_content_hash_different_content: PASSED");
}

// ============================================================================
// Integration Tests: Claude Code Session Watcher
// ============================================================================

/// Test that ClaudeCodeSessionWatcher detects file writes.
#[tokio::test]
async fn test_session_file_watcher_detects_writes_claude_code() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.jsonl");

    // Create initial file with one entry
    let entry1 = claude_user_message("First message", None);
    fs::write(&session_path, format!("{}\n", entry1))
        .await
        .expect("Failed to write initial file");

    let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start watcher");

    // Wait for initial entry to be detected
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout waiting for first event")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::UserMessage { .. }),
        "First event should be UserMessage"
    );

    // Append another entry
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&session_path)
        .await
        .expect("Failed to open file for append");

    let entry2 = claude_assistant_message("Response", &claude_entry_uuid(&entry1));
    file.write_all(format!("{}\n", entry2).as_bytes())
        .await
        .expect("Failed to append");
    file.flush().await.expect("Failed to flush");

    // Wait for second entry
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout waiting for second event")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::AgentMessage { .. }),
        "Second event should be AgentMessage"
    );

    watcher.stop().await.expect("Failed to stop watcher");
    assert!(!watcher.is_running());

    info!("test_session_file_watcher_detects_writes_claude_code: PASSED");
}

/// Test ClaudeCodeSessionWatcher with start_from_end option.
#[tokio::test]
async fn test_session_file_watcher_start_from_end_claude_code() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.jsonl");

    // Create file with multiple entries
    let entry1 = claude_user_message("Old message 1", None);
    let entry2 = claude_assistant_message("Old message 2", &claude_entry_uuid(&entry1));
    fs::write(&session_path, format!("{}\n{}\n", entry1, entry2))
        .await
        .expect("Failed to write initial file");

    let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());

    // Start from end - should not receive existing entries
    let mut rx = watcher.start(true).await.expect("Failed to start watcher");

    // Give watcher time to start and seek to end
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Append new entry
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&session_path)
        .await
        .expect("Failed to open file");

    let entry3 = claude_user_message("New message", Some(&claude_entry_uuid(&entry2)));
    file.write_all(format!("{}\n", entry3).as_bytes())
        .await
        .expect("Failed to append");
    file.flush().await.expect("Failed to flush");

    // Should only receive the new entry
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    match &event.entry_type {
        SessionEntryType::UserMessage { content } => {
            assert_eq!(content, "New message");
        }
        _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
    }

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_start_from_end_claude_code: PASSED");
}

/// Test ClaudeCodeSessionWatcher with batched writes.
#[tokio::test]
async fn test_session_file_watcher_batched_claude_code() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.jsonl");

    // Start with empty file
    fs::write(&session_path, "").await.expect("Failed to create file");

    let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start watcher");

    // Write multiple entries at once, threaded as a real transcript is.
    let first = claude_user_message("Message 1", None);
    let second = claude_assistant_message("Response 1", &claude_entry_uuid(&first));
    let third = claude_user_message("Message 2", Some(&claude_entry_uuid(&second)));
    let fourth = claude_assistant_message("Response 2", &claude_entry_uuid(&third));
    let fifth = claude_tool_use("Read", "toolu_001", &claude_entry_uuid(&fourth));
    let entries = [first, second, third, fourth, fifth];

    let content = entries.join("\n") + "\n";
    fs::write(&session_path, content).await.expect("Failed to write");

    // Should receive all entries
    let mut received = 0;
    while received < 5 {
        match timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(_)) => received += 1,
            Ok(None) => panic!("Channel closed after {} events", received),
            Err(_) => panic!("Timeout after {} events", received),
        }
    }

    assert_eq!(received, 5);
    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_batched_claude_code: PASSED");
}

// ============================================================================
// Integration Tests: Codex Session Watcher
// ============================================================================

/// Test that CodexSessionWatcher detects file writes.
#[tokio::test]
async fn test_session_file_watcher_detects_writes_codex() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.rollout.jsonl");

    // Create initial file with header
    let header = codex_session_meta();
    fs::write(&session_path, format!("{}\n", header))
        .await
        .expect("Failed to write");

    let mut watcher = CodexSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start");

    // Should receive header
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::SessionHeader { .. }),
        "First event should be SessionHeader"
    );

    // Append message
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&session_path)
        .await
        .expect("Failed to open");

    let message = codex_message("assistant", "Hello from Codex!");
    file.write_all(format!("{}\n", message).as_bytes())
        .await
        .expect("Failed to write");
    file.flush().await.expect("Failed to flush");

    // Should receive message
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::AgentMessage { .. }),
        "Second event should be AgentMessage"
    );

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_detects_writes_codex: PASSED");
}

/// Test CodexSessionWatcher with shell call entries.
///
/// Note: Shell calls with output emit BOTH ToolUse and ToolResult events.
/// This test verifies the correct event sequence after the fix that ensures
/// tool output is not lost.
#[tokio::test]
async fn test_session_file_watcher_shell_calls_codex() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.rollout.jsonl");

    let entries = [
        codex_session_meta(),
        codex_message("user", "Run ls command"),
        codex_shell_call("ls -la", "file1.txt\\nfile2.txt"),
        codex_message("assistant", "Here are the files."),
    ];

    fs::write(&session_path, entries.join("\n") + "\n")
        .await
        .expect("Failed to write");

    let mut watcher = CodexSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start");

    // Collect all events
    // The 4 JSONL entries produce 5 events because shell calls with output
    // emit both ToolUse and ToolResult:
    // 1. SessionHeader (from session_meta)
    // 2. UserMessage (from user message)
    // 3. ToolUse (from shell call)
    // 4. ToolResult (from shell call output)
    // 5. AgentMessage (from assistant message)
    let mut events = Vec::new();
    while events.len() < 5 {
        match timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(e)) => events.push(e),
            Ok(None) => break,
            Err(_) => break,
        }
    }

    assert_eq!(
        events.len(),
        5,
        "Should receive 5 events (shell call with output emits both ToolUse and ToolResult)"
    );

    // Verify event types
    assert!(matches!(
        events[0].entry_type,
        SessionEntryType::SessionHeader { .. }
    ));
    assert!(matches!(
        events[1].entry_type,
        SessionEntryType::UserMessage { .. }
    ));
    assert!(matches!(
        events[2].entry_type,
        SessionEntryType::ToolUse { .. }
    ));
    assert!(matches!(
        events[3].entry_type,
        SessionEntryType::ToolResult { .. }
    ));
    assert!(matches!(
        events[4].entry_type,
        SessionEntryType::AgentMessage { .. }
    ));

    // Verify shell call ToolUse details
    if let SessionEntryType::ToolUse {
        tool_name, args, ..
    } = &events[2].entry_type
    {
        assert_eq!(tool_name, "Bash");
        assert_eq!(args.get("command").unwrap(), "ls -la");
    }

    // Verify shell call ToolResult details
    if let SessionEntryType::ToolResult {
        tool_id,
        content,
        is_error,
    } = &events[3].entry_type
    {
        assert_eq!(tool_id, "call_abc123");
        assert!(content.contains("file1.txt"));
        assert!(!is_error, "Completed shell call should not be an error");
    }

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_shell_calls_codex: PASSED");
}

// ============================================================================
// Integration Tests: Goose Session Watcher
// ============================================================================

/// Test that GooseSessionWatcher detects file writes.
#[tokio::test]
async fn test_session_file_watcher_detects_writes_goose() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("20250115_120000.jsonl");

    // Create initial file with header
    let header = goose_header("test-session");
    fs::write(&session_path, format!("{}\n", header))
        .await
        .expect("Failed to write");

    let mut watcher = GooseSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start");

    // Should receive header
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::SessionHeader { .. }),
        "First event should be SessionHeader"
    );

    // Append message
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&session_path)
        .await
        .expect("Failed to open");

    let message = goose_assistant_message("Hello from Goose!");
    file.write_all(format!("{}\n", message).as_bytes())
        .await
        .expect("Failed to write");
    file.flush().await.expect("Failed to flush");

    // Should receive message
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::AgentMessage { .. }),
        "Second event should be AgentMessage"
    );

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_detects_writes_goose: PASSED");
}

/// Test GooseSessionWatcher with batched conversation.
#[tokio::test]
async fn test_session_file_watcher_conversation_goose() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("20250115_120000.jsonl");

    let entries = [
        goose_header("test-session"),
        goose_user_message("What is 2+2?"),
        goose_assistant_message("2+2 equals 4."),
        goose_user_message("Thanks!"),
        goose_assistant_message("You're welcome!"),
    ];

    fs::write(&session_path, entries.join("\n") + "\n")
        .await
        .expect("Failed to write");

    let mut watcher = GooseSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start");

    // Collect all events
    let mut events = Vec::new();
    while events.len() < 5 {
        match timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(e)) => events.push(e),
            Ok(None) => break,
            Err(_) => break,
        }
    }

    assert_eq!(events.len(), 5, "Should receive 5 events");

    // Verify alternating message types
    assert!(matches!(
        events[0].entry_type,
        SessionEntryType::SessionHeader { .. }
    ));
    assert!(matches!(
        events[1].entry_type,
        SessionEntryType::UserMessage { .. }
    ));
    assert!(matches!(
        events[2].entry_type,
        SessionEntryType::AgentMessage { .. }
    ));
    assert!(matches!(
        events[3].entry_type,
        SessionEntryType::UserMessage { .. }
    ));
    assert!(matches!(
        events[4].entry_type,
        SessionEntryType::AgentMessage { .. }
    ));

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_conversation_goose: PASSED");
}

// ============================================================================
// Integration Tests: OpenCode Session Watcher
// ============================================================================

/// Test that agent type inference correctly identifies OpenCode session files.
#[test]
fn test_session_file_agent_type_inference_opencode() {
    init_test_tracing();

    let test_cases = [
        (
            "/home/user/.local/share/opencode/sessions/session-123.json",
            AgentType::OpenCode,
        ),
        (
            "/Users/dev/.local/share/opencode/sessions/abc-def-ghi.json",
            AgentType::OpenCode,
        ),
    ];

    for (path, expected) in &test_cases {
        let result = infer_agent_type_from_path(std::path::Path::new(path));
        assert_eq!(
            result, *expected,
            "Agent type inference failed for path: {}",
            path
        );
    }

    info!("test_session_file_agent_type_inference_opencode: PASSED");
}

/// Test that OpenCodeSessionWatcher detects file writes.
///
/// OpenCode uses a single JSON file that is rewritten on each update,
/// unlike JSONL-based agents that append entries.
#[tokio::test]
async fn test_session_file_watcher_detects_writes_opencode() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.json");

    // Create initial session with one message
    let initial = opencode_session(vec![opencode_user_message("First message")]);
    fs::write(&session_path, &initial).await.expect("Failed to write initial file");

    let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start watcher");

    // Wait for initial entry to be detected
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout waiting for first event")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::UserMessage { .. }),
        "First event should be UserMessage"
    );

    // Update the file with additional message (OpenCode rewrites the file)
    let updated = opencode_session(vec![
        opencode_user_message("First message"),
        opencode_assistant_message("Response to first message"),
    ]);

    // Brief delay to ensure different modification time
    tokio::time::sleep(Duration::from_millis(100)).await;
    fs::write(&session_path, &updated).await.expect("Failed to update file");

    // Wait for second entry
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout waiting for second event")
        .expect("Channel closed");

    assert!(
        matches!(event.entry_type, SessionEntryType::AgentMessage { .. }),
        "Second event should be AgentMessage"
    );

    watcher.stop().await.expect("Failed to stop watcher");
    assert!(!watcher.is_running());

    info!("test_session_file_watcher_detects_writes_opencode: PASSED");
}

/// Test OpenCodeSessionWatcher with start_from_end option.
#[tokio::test]
async fn test_session_file_watcher_start_from_end_opencode() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.json");

    // Create file with multiple messages
    let initial = opencode_session(vec![
        opencode_user_message("Old message 1"),
        opencode_assistant_message("Old message 2"),
    ]);
    fs::write(&session_path, &initial).await.expect("Failed to write initial file");

    let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());

    // Start from end - should not receive existing entries
    let mut rx = watcher.start(true).await.expect("Failed to start watcher");

    // Give watcher time to start and count existing messages
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Update file with new message (OpenCode rewrites the file)
    let updated = opencode_session(vec![
        opencode_user_message("Old message 1"),
        opencode_assistant_message("Old message 2"),
        opencode_user_message("New message"),
    ]);

    // Brief delay to ensure different modification time
    tokio::time::sleep(Duration::from_millis(100)).await;
    fs::write(&session_path, &updated).await.expect("Failed to update file");

    // Should only receive the new entry
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    match &event.entry_type {
        SessionEntryType::UserMessage { content } => {
            assert_eq!(content, "New message");
        }
        _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
    }

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_start_from_end_opencode: PASSED");
}

/// Test OpenCodeSessionWatcher with tool call sequence.
#[tokio::test]
async fn test_session_file_watcher_tool_calls_opencode() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.json");

    // Create session with a complete tool call sequence
    let session = opencode_session(vec![
        opencode_user_message("Run ls command"),
        opencode_tool_call_message("shell", "call_123"),
        opencode_tool_result_message("call_123", "file1.txt\nfile2.txt"),
        opencode_assistant_message("The directory contains file1.txt and file2.txt"),
    ]);
    fs::write(&session_path, &session).await.expect("Failed to write");

    let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start");

    // Collect all events
    let mut events = Vec::new();
    while events.len() < 4 {
        match timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(e)) => events.push(e),
            Ok(None) => break,
            Err(_) => break,
        }
    }

    assert_eq!(events.len(), 4, "Should receive 4 events");

    // Verify event types
    assert!(matches!(
        events[0].entry_type,
        SessionEntryType::UserMessage { .. }
    ));
    assert!(matches!(
        events[1].entry_type,
        SessionEntryType::ToolUse { .. }
    ));
    assert!(matches!(
        events[2].entry_type,
        SessionEntryType::ToolResult { .. }
    ));
    assert!(matches!(
        events[3].entry_type,
        SessionEntryType::AgentMessage { .. }
    ));

    // Verify tool call details
    if let SessionEntryType::ToolUse {
        tool_name,
        tool_id,
        args,
    } = &events[1].entry_type
    {
        assert_eq!(tool_name, "shell");
        assert_eq!(tool_id, &Some("call_123".to_string()));
        assert!(args.get("command").is_some());
    }

    // Verify tool result details
    if let SessionEntryType::ToolResult {
        tool_id,
        content,
        is_error,
    } = &events[2].entry_type
    {
        assert_eq!(tool_id, "call_123");
        assert!(content.contains("file1.txt"));
        assert!(!is_error);
    }

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_tool_calls_opencode: PASSED");
}

/// Test OpenCodeSessionWatcher with batched writes.
#[tokio::test]
async fn test_session_file_watcher_batched_opencode() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.json");

    // Start with empty session
    let empty = opencode_session(vec![]);
    fs::write(&session_path, &empty).await.expect("Failed to create file");

    let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start watcher");

    // Give watcher time to start
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Write multiple messages at once (OpenCode rewrites the file)
    let updated = opencode_session(vec![
        opencode_user_message("Message 1"),
        opencode_assistant_message("Response 1"),
        opencode_user_message("Message 2"),
        opencode_assistant_message("Response 2"),
        opencode_user_message("Message 3"),
    ]);
    fs::write(&session_path, &updated).await.expect("Failed to write");

    // Should receive all entries
    let mut received = 0;
    while received < 5 {
        match timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(_)) => received += 1,
            Ok(None) => panic!("Channel closed after {} events", received),
            Err(_) => panic!("Timeout after {} events", received),
        }
    }

    assert_eq!(received, 5);
    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_batched_opencode: PASSED");
}

// ============================================================================
// Integration Tests: Watcher Lifecycle
// ============================================================================

/// Test that watchers wait for file creation.
#[tokio::test]
async fn test_session_file_watcher_waits_for_file() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("nonexistent.jsonl");

    let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
    let mut rx = watcher.start(false).await.expect("Failed to start watcher");

    // Give watcher time to start waiting
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Now create the file with an entry
    let entry = claude_user_message("Created after start", None);
    fs::write(&session_path, format!("{}\n", entry))
        .await
        .expect("Failed to write file");

    // Should receive the entry
    let event = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    match &event.entry_type {
        SessionEntryType::UserMessage { content } => {
            assert_eq!(content, "Created after start");
        }
        _ => panic!("Expected UserMessage"),
    }

    watcher.stop().await.expect("Failed to stop");

    info!("test_session_file_watcher_waits_for_file: PASSED");
}

/// Test that watchers can be stopped and restarted.
#[tokio::test]
async fn test_session_file_watcher_stop_and_restart() {
    init_test_tracing();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let session_path = temp_dir.path().join("session.jsonl");

    let entry = claude_user_message("Test message", None);
    fs::write(&session_path, format!("{}\n", entry)).await.expect("Failed to write");

    let mut watcher = ClaudeCodeSessionWatcher::new(session_path);

    // Start
    let mut rx1 = watcher.start(false).await.expect("Failed to start");
    assert!(watcher.is_running());

    // Receive entry
    timeout(Duration::from_secs(2), rx1.recv())
        .await
        .expect("Timeout")
        .expect("Channel closed");

    // Stop
    watcher.stop().await.expect("Failed to stop");
    assert!(!watcher.is_running());

    // Restart
    let _ = watcher.start(true).await.expect("Failed to restart");
    assert!(watcher.is_running());

    watcher.stop().await.expect("Failed to stop again");

    info!("test_session_file_watcher_stop_and_restart: PASSED");
}

// ============================================================================
// Integration Tests: Cross-Agent Correlation (PTY + Session File)
// ============================================================================

/// Test content hash can be used for deduplication between PTY and session file messages.
///
/// This test simulates the scenario where the same message is detected from both
/// PTY output (via AgentOutputMatcher) and the session file (via SessionFileWatcher).
/// The content hash should match for the same message content.
#[tokio::test]
async fn test_pty_session_file_correlation() {
    init_test_tracing();

    // Simulated PTY-detected message content
    let pty_message = "I'll help you create that file.";

    // Simulated session file entry content
    let session_message = "I'll help you create that file.";

    // Content hashes should match for identical content
    let pty_hash = content_hash(pty_message);
    let session_hash = content_hash(session_message);

    assert_eq!(
        pty_hash, session_hash,
        "Content hashes should match for identical messages"
    );

    // Test with whitespace variations (common in PTY output)
    let pty_with_whitespace = "  I'll help you create that file.  ";
    let pty_hash_ws = content_hash(pty_with_whitespace);

    assert_eq!(
        pty_hash_ws, session_hash,
        "Content hashes should match after whitespace normalization"
    );

    info!("test_pty_session_file_correlation: PASSED");
}
