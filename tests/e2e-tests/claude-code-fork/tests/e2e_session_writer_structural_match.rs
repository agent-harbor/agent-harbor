// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Structural Validation Tests for ClaudeCodeSessionWriter (M4)
//!
//! This module provides comprehensive structural validation tests that verify
//! ClaudeCodeSessionWriter produces valid Claude Code session files conforming
//! to the format specification documented in `specs/Research/Claude-Session-File-Format.md`.
//!
//! # Test Strategy
//!
//! Since Claude Code binary may not be available in CI environments, these tests use
//! structural validation rather than direct comparison with native Claude Code output.
//! The tests verify:
//!
//! 1. **UUID Threading**: Each entry's `parentUuid` correctly chains to the previous entry's `uuid`
//! 2. **Entry Types**: Proper `type` field values ("user", "assistant")
//! 3. **Tool Use/Result Pairing**: `tool_use_id` in results matches `id` in tool_use blocks
//! 4. **Timestamp Format**: ISO 8601 with millisecond precision (YYYY-MM-DDTHH:MM:SS.mmmZ)
//! 5. **JSONL Format**: Each line is valid, self-contained JSON
//! 6. **Storage Path Pattern**: `~/.claude/projects/<encoded-path>/<session>.jsonl`
//! 7. **Message Structure**: Correct role, content structure for user/assistant messages
//!
//! # References
//!
//! - Claude Code session format spec: specs/Research/Claude-Session-File-Format.md
//! - ClaudeCodeSessionWriter implementation: crates/ah-agents/src/claude_code/session_writer.rs

use ah_agents::ClaudeCodeSessionWriter;
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tempfile::TempDir;
use uuid::Uuid;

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
// Test Data Structures for Parsing Claude Code Session Format
// ============================================================================

/// Parsed Claude Code session entry for structural validation.
///
/// This structure matches the format documented in `specs/Research/Claude-Session-File-Format.md`.
/// Fields use camelCase as per Claude Code's native format.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ParsedEntry {
    /// UUID of the parent entry (null for first entry)
    parent_uuid: Option<String>,
    /// Whether this is part of a sidechain conversation
    is_sidechain: bool,
    /// User type (always "external" for CLI users)
    user_type: String,
    /// Current working directory
    cwd: String,
    /// Session identifier
    session_id: String,
    /// Claude Code version
    version: String,
    /// Git branch (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    git_branch: Option<String>,
    /// Entry type: "user" or "assistant"
    #[serde(rename = "type")]
    entry_type: String,
    /// Message content
    message: ParsedMessage,
    /// Entry UUID
    uuid: String,
    /// ISO 8601 timestamp with millisecond precision
    timestamp: String,
    /// Tool use result data (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_use_result: Option<serde_json::Value>,
    /// Request ID (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
}

/// Parsed message structure within a session entry.
#[derive(Debug, Clone, Deserialize, Serialize)]
struct ParsedMessage {
    /// Role: "user" or "assistant"
    role: String,
    /// Content: string for user messages, array for assistant messages
    content: serde_json::Value,
    /// Message ID (optional, for assistant messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// Message type (optional, for assistant messages)
    #[serde(skip_serializing_if = "Option::is_none", rename = "type")]
    message_type: Option<String>,
    /// Model identifier (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

// ============================================================================
// Test Timeline Builders
// ============================================================================

/// Create a comprehensive test timeline with multiple event types.
///
/// This timeline exercises all supported event kinds:
/// - AgentMessage (regular and thinking)
/// - ToolExecution (success and error)
///
/// The timeline simulates a realistic Claude Code session.
fn create_comprehensive_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "e2e-structural-match-session".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("main")
    .with_model("claude-3-opus-20240229");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Event 0: Assistant message - greeting
    timeline.push_event(ObservedEvent::new(
        "evt-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you with your task.".to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Event 1: Tool execution - Read file (success)
    timeline.push_event(ObservedEvent::new(
        "evt-002".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("src/main.rs").to_string_lossy()
            }),
            result: ToolResult::success("fn main() {\n    println!(\"Hello!\");\n}"),
            duration_ms: 15,
        },
        100,
    ));

    // Event 2: Assistant message - analysis
    timeline.push_event(ObservedEvent::new(
        "evt-003".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I've read the file. It contains a simple main function.".to_string(),
            is_thinking: false,
        },
        200,
    ));

    // Event 3: Tool execution - Write file (success)
    timeline.push_event(ObservedEvent::new(
        "evt-004".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Write".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("test.txt").to_string_lossy(),
                "content": "Test content"
            }),
            result: ToolResult::success("Successfully wrote to test.txt"),
            duration_ms: 10,
        },
        300,
    ));

    // Event 4: Tool execution - Read nonexistent file (error)
    timeline.push_event(ObservedEvent::new(
        "evt-005".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "file_path": "/nonexistent/file.txt"
            }),
            result: ToolResult::error("ENOENT: No such file or directory"),
            duration_ms: 5,
        },
        400,
    ));

    // Event 5: Assistant message - final response
    timeline.push_event(ObservedEvent::new(
        "evt-006".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Task completed. I encountered an error reading the nonexistent file."
                .to_string(),
            is_thinking: false,
        },
        500,
    ));

    timeline
}

/// Create a timeline with thinking messages to test their exclusion.
fn create_timeline_with_thinking(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "e2e-thinking-test-session".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("claude-3-opus-20240229");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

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

    // Another thinking message (should be excluded)
    timeline.push_event(ObservedEvent::new(
        "evt-thinking-2".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Considering the best approach...".to_string(),
            is_thinking: true,
        },
        200,
    ));

    // Tool execution
    timeline.push_event(ObservedEvent::new(
        "evt-tool-1".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({ "command": "ls -la" }),
            result: ToolResult::success("file1.txt\nfile2.txt"),
            duration_ms: 20,
        },
        300,
    ));

    // Final regular message
    timeline.push_event(ObservedEvent::new(
        "evt-regular-2".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Done!".to_string(),
            is_thinking: false,
        },
        400,
    ));

    timeline
}

/// Create a timeline with multiple consecutive tool executions.
fn create_multi_tool_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "e2e-multi-tool-session".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("feature-branch")
    .with_model("claude-3-sonnet-20240229");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Initial message
    timeline.push_event(ObservedEvent::new(
        "evt-msg-1".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll perform multiple operations.".to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Tool 1: Glob
    timeline.push_event(ObservedEvent::new(
        "evt-tool-glob".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Glob".to_string(),
            args: serde_json::json!({ "pattern": "**/*.rs" }),
            result: ToolResult::success("src/main.rs\nsrc/lib.rs"),
            duration_ms: 50,
        },
        100,
    ));

    // Tool 2: Grep
    timeline.push_event(ObservedEvent::new(
        "evt-tool-grep".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Grep".to_string(),
            args: serde_json::json!({
                "pattern": "fn main",
                "path": workspace_path.to_string_lossy()
            }),
            result: ToolResult::success("src/main.rs:1:fn main() {"),
            duration_ms: 30,
        },
        200,
    ));

    // Tool 3: Read
    timeline.push_event(ObservedEvent::new(
        "evt-tool-read".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({ "file_path": "src/main.rs" }),
            result: ToolResult::success("fn main() {}"),
            duration_ms: 10,
        },
        300,
    ));

    // Final message
    timeline.push_event(ObservedEvent::new(
        "evt-msg-2".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Found and read the files.".to_string(),
            is_thinking: false,
        },
        400,
    ));

    timeline
}

// ============================================================================
// Parsing Utilities
// ============================================================================

/// Parse a JSONL session file into entries.
fn parse_session_entries(content: &[u8]) -> anyhow::Result<Vec<ParsedEntry>> {
    let content_str = std::str::from_utf8(content)?;
    let mut entries = Vec::new();

    for (line_num, line) in content_str.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry: ParsedEntry = serde_json::from_str(line)
            .map_err(|e| anyhow::anyhow!("Failed to parse line {}: {}", line_num + 1, e))?;
        entries.push(entry);
    }

    Ok(entries)
}

/// Extract tool_use block IDs from an entry's content.
fn extract_tool_use_ids(entry: &ParsedEntry) -> Vec<String> {
    let mut ids = Vec::new();

    if let serde_json::Value::Array(blocks) = &entry.message.content {
        for block in blocks {
            if let Some(block_type) = block.get("type").and_then(|v| v.as_str()) {
                if block_type == "tool_use" {
                    if let Some(id) = block.get("id").and_then(|v| v.as_str()) {
                        ids.push(id.to_string());
                    }
                }
            }
        }
    }

    ids
}

/// Extract tool_result block tool_use_ids from an entry's content.
fn extract_tool_result_ids(entry: &ParsedEntry) -> Vec<String> {
    let mut ids = Vec::new();

    if let serde_json::Value::Array(blocks) = &entry.message.content {
        for block in blocks {
            if let Some(block_type) = block.get("type").and_then(|v| v.as_str()) {
                if block_type == "tool_result" {
                    if let Some(id) = block.get("tool_use_id").and_then(|v| v.as_str()) {
                        ids.push(id.to_string());
                    }
                }
            }
        }
    }

    ids
}

/// Check if an entry is an assistant message with a tool_use block.
fn is_tool_use_entry(entry: &ParsedEntry) -> bool {
    if entry.entry_type != "assistant" {
        return false;
    }

    if let serde_json::Value::Array(blocks) = &entry.message.content {
        blocks
            .iter()
            .any(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_use"))
    } else {
        false
    }
}

/// Check if an entry is a user message with a tool_result block.
fn is_tool_result_entry(entry: &ParsedEntry) -> bool {
    if entry.entry_type != "user" {
        return false;
    }

    if let serde_json::Value::Array(blocks) = &entry.message.content {
        blocks
            .iter()
            .any(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
    } else {
        false
    }
}

// ============================================================================
// Structural Validation Tests
// ============================================================================

/// E2E Test: UUID Threading Validation
///
/// Verifies that each entry's `parentUuid` correctly chains to the previous entry's `uuid`,
/// forming a proper linked list structure as specified in the Claude Code session format.
///
/// # Validation Rules
///
/// - First entry: `parentUuid` must be `null`
/// - Subsequent entries: `parentUuid` must equal the previous entry's `uuid`
/// - All UUIDs must be valid UUID v4 format
/// - All UUIDs must be unique
#[test]
fn e2e_claude_session_writer_uuid_threading() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_uuid_threading");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session entries");

    assert!(!entries.is_empty(), "Session should have entries");

    // Verify first entry has no parent
    assert!(
        entries[0].parent_uuid.is_none(),
        "First entry must have parentUuid: null"
    );

    // Verify UUID threading chain
    for i in 1..entries.len() {
        let current = &entries[i];
        let previous = &entries[i - 1];

        assert_eq!(
            current.parent_uuid,
            Some(previous.uuid.clone()),
            "Entry {} parentUuid should equal entry {} uuid.\n\
             Expected: {:?}\n\
             Got: {:?}",
            i,
            i - 1,
            Some(&previous.uuid),
            &current.parent_uuid
        );
    }

    // Verify all UUIDs are valid format
    for (i, entry) in entries.iter().enumerate() {
        Uuid::parse_str(&entry.uuid)
            .unwrap_or_else(|_| panic!("Entry {} has invalid UUID format: {}", i, entry.uuid));
    }

    // Verify all UUIDs are unique
    let uuids: Vec<&String> = entries.iter().map(|e| &e.uuid).collect();
    let unique_uuids: HashSet<&String> = uuids.iter().cloned().collect();
    assert_eq!(
        uuids.len(),
        unique_uuids.len(),
        "All UUIDs must be unique. Found {} entries but only {} unique UUIDs",
        uuids.len(),
        unique_uuids.len()
    );

    tracing::info!(
        "UUID threading validated: {} entries with proper chain",
        entries.len()
    );
}

/// E2E Test: Entry Types Validation
///
/// Verifies that entry `type` field matches the expected values and is consistent
/// with the message role:
///
/// - `type: "user"` entries must have `message.role: "user"`
/// - `type: "assistant"` entries must have `message.role: "assistant"`
#[test]
fn e2e_claude_session_writer_entry_types() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_entry_types");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session entries");

    for (i, entry) in entries.iter().enumerate() {
        // Entry type must be "user" or "assistant"
        assert!(
            entry.entry_type == "user" || entry.entry_type == "assistant",
            "Entry {} has invalid type: '{}'. Must be 'user' or 'assistant'",
            i,
            entry.entry_type
        );

        // Entry type must match message role
        assert_eq!(
            entry.entry_type, entry.message.role,
            "Entry {} type '{}' does not match message role '{}'",
            i, entry.entry_type, entry.message.role
        );

        // Assistant messages should have additional metadata
        if entry.entry_type == "assistant" {
            assert!(
                entry.message.id.is_some(),
                "Assistant entry {} should have message.id",
                i
            );

            let msg_id = entry.message.id.as_ref().unwrap();
            assert!(
                msg_id.starts_with("msg_"),
                "Assistant entry {} message.id '{}' should start with 'msg_'",
                i,
                msg_id
            );

            assert_eq!(
                entry.message.message_type,
                Some("message".to_string()),
                "Assistant entry {} should have message.type: 'message'",
                i
            );
        }
    }

    // Count entry types for verification
    let user_count = entries.iter().filter(|e| e.entry_type == "user").count();
    let assistant_count = entries.iter().filter(|e| e.entry_type == "assistant").count();

    tracing::info!(
        "Entry types validated: {} user, {} assistant",
        user_count,
        assistant_count
    );
}

/// E2E Test: Tool Use/Result Pairing Validation
///
/// Verifies that tool_use and tool_result entries are properly paired:
///
/// - Each tool_use block has a unique ID in format "toolu_..."
/// - Each tool_result block references a valid tool_use_id
/// - tool_result immediately follows its corresponding tool_use
#[test]
fn e2e_claude_session_writer_tool_use_result_pairing() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_tool_use_result_pairing");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_multi_tool_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session entries");

    // Collect all tool_use IDs and tool_result references
    let mut tool_use_ids: HashMap<String, usize> = HashMap::new();
    let mut tool_result_refs: HashMap<String, usize> = HashMap::new();

    for (i, entry) in entries.iter().enumerate() {
        if is_tool_use_entry(entry) {
            for id in extract_tool_use_ids(entry) {
                assert!(
                    id.starts_with("toolu_"),
                    "Tool use ID '{}' at entry {} should start with 'toolu_'",
                    id,
                    i
                );
                assert!(
                    tool_use_ids.insert(id.clone(), i).is_none(),
                    "Duplicate tool_use ID found: {}",
                    id
                );
            }
        }

        if is_tool_result_entry(entry) {
            for id in extract_tool_result_ids(entry) {
                tool_result_refs.insert(id, i);
            }
        }
    }

    // Verify each tool_result references a valid tool_use
    for (ref_id, result_idx) in &tool_result_refs {
        assert!(
            tool_use_ids.contains_key(ref_id),
            "tool_result at entry {} references unknown tool_use_id: {}",
            result_idx,
            ref_id
        );

        let use_idx = tool_use_ids.get(ref_id).unwrap();
        assert!(
            *result_idx > *use_idx,
            "tool_result at entry {} comes before tool_use at entry {} for ID {}",
            result_idx,
            use_idx,
            ref_id
        );

        // tool_result should immediately follow tool_use (consecutive entries)
        assert_eq!(
            *result_idx,
            *use_idx + 1,
            "tool_result at entry {} should immediately follow tool_use at entry {} for ID {}",
            result_idx,
            use_idx,
            ref_id
        );
    }

    // Verify counts match
    assert_eq!(
        tool_use_ids.len(),
        tool_result_refs.len(),
        "Number of tool_use ({}) and tool_result ({}) entries should match",
        tool_use_ids.len(),
        tool_result_refs.len()
    );

    tracing::info!(
        "Tool use/result pairing validated: {} pairs",
        tool_use_ids.len()
    );
}

/// E2E Test: Timestamp Format Validation
///
/// Verifies that all timestamps conform to ISO 8601 format with millisecond precision:
/// `YYYY-MM-DDTHH:MM:SS.mmmZ`
///
/// # Validation Rules
///
/// - Contains 'T' separator between date and time
/// - Ends with 'Z' (UTC timezone)
/// - Parseable as RFC 3339 timestamp
/// - Timestamps are chronologically ordered (non-decreasing)
#[test]
fn e2e_claude_session_writer_timestamp_format() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_timestamp_format");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session entries");

    let mut previous_ts: Option<DateTime<Utc>> = None;

    for (i, entry) in entries.iter().enumerate() {
        let ts = &entry.timestamp;

        // Must contain 'T' separator
        assert!(
            ts.contains('T'),
            "Entry {} timestamp '{}' must contain 'T' separator",
            i,
            ts
        );

        // Must end with 'Z' (UTC)
        assert!(
            ts.ends_with('Z'),
            "Entry {} timestamp '{}' must end with 'Z' (UTC)",
            i,
            ts
        );

        // Must be parseable as RFC 3339
        let parsed = DateTime::parse_from_rfc3339(ts).unwrap_or_else(|e| {
            panic!(
                "Entry {} timestamp '{}' is not valid RFC 3339: {}",
                i, ts, e
            )
        });

        // Should have millisecond precision (at least 23 chars: YYYY-MM-DDTHH:MM:SS.mmmZ)
        assert!(
            ts.len() >= 24,
            "Entry {} timestamp '{}' should have millisecond precision",
            i,
            ts
        );

        // Timestamps should be non-decreasing (chronologically ordered)
        let current_utc = parsed.with_timezone(&Utc);
        if let Some(prev) = previous_ts {
            assert!(
                current_utc >= prev,
                "Entry {} timestamp {} is before entry {} timestamp {}",
                i,
                current_utc,
                i - 1,
                prev
            );
        }
        previous_ts = Some(current_utc);
    }

    tracing::info!("Timestamp format validated for {} entries", entries.len());
}

/// E2E Test: JSONL Format Correctness
///
/// Verifies that the generated session file is valid JSONL:
///
/// - Each line is valid, self-contained JSON
/// - No multi-line JSON entries
/// - Each line represents a JSON object (not array or primitive)
/// - Required fields are present in each entry
#[test]
fn e2e_claude_session_writer_jsonl_format() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_jsonl_format");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    // Verify MIME type
    assert_eq!(
        content.mime_type, "application/x-jsonlines",
        "MIME type should be application/x-jsonlines"
    );

    // Verify checksum
    assert!(content.verify_checksum(), "Checksum should be valid");

    let content_str = content.as_str().expect("Content should be valid UTF-8");

    // Required fields per Claude Code session format spec
    let required_fields = [
        "parentUuid",
        "isSidechain",
        "userType",
        "cwd",
        "sessionId",
        "version",
        "type",
        "message",
        "uuid",
        "timestamp",
    ];

    for (line_num, line) in content_str.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }

        // Each line must be valid JSON
        let value: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|e| {
            panic!(
                "Line {} is not valid JSON: {}\nContent: {}",
                line_num, e, line
            )
        });

        // Must be a JSON object
        assert!(
            value.is_object(),
            "Line {} must be a JSON object, got: {}",
            line_num,
            value
        );

        let obj = value.as_object().unwrap();

        // Check required fields
        for field in &required_fields {
            assert!(
                obj.contains_key(*field),
                "Line {} missing required field '{}'",
                line_num,
                field
            );
        }

        // Verify no newlines within JSON values (no multi-line entries)
        // This is implicitly validated by successful parsing, but let's be explicit
        assert!(
            !line.contains('\n'),
            "Line {} contains embedded newlines",
            line_num
        );
    }

    let line_count = content_str.lines().count();
    tracing::info!(
        "JSONL format validated: {} lines, all self-contained",
        line_count
    );
}

/// E2E Test: Storage Path Pattern Validation
///
/// Verifies that the storage pattern follows Claude Code conventions:
/// `~/.claude/projects/<encoded-path>/<session>.jsonl`
///
/// Path encoding rules:
/// - `/` is replaced with `-`
/// - Example: `/home/user/project` becomes `-home-user-project`
#[test]
fn e2e_claude_session_writer_storage_path_pattern() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_storage_path_pattern");

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());

    // Test various project paths
    let test_cases = vec![
        ("/home/user/project", "-home-user-project"),
        ("/", "-"),
        ("/tmp", "-tmp"),
        ("/home/user/code/my-project", "-home-user-code-my-project"),
        ("/Users/dev/workspace", "-Users-dev-workspace"),
    ];

    for (project_path, expected_encoded) in &test_cases {
        let pattern = writer.storage_pattern(Path::new(project_path));
        // Use forward-slash normalization for cross-platform comparison
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");

        // Should contain .claude/projects directory
        assert!(
            pattern_str.contains(".claude/projects"),
            "Storage pattern for '{}' should contain '.claude/projects'.\n\
             Got: {}",
            project_path,
            pattern_str
        );

        // Should contain the encoded project path
        assert!(
            pattern_str.ends_with(expected_encoded),
            "Storage pattern for '{}' should end with encoded path '{}'.\n\
             Got: {}",
            project_path,
            expected_encoded,
            pattern_str
        );
    }

    // Verify file extension
    assert_eq!(
        writer.file_extension(),
        "jsonl",
        "File extension should be 'jsonl'"
    );

    // Verify agent type
    assert_eq!(
        writer.agent_type(),
        AgentType::ClaudeCode,
        "Agent type should be ClaudeCode"
    );

    tracing::info!(
        "Storage path pattern validated for {} test cases",
        test_cases.len()
    );
}

/// E2E Test: Thinking Messages Exclusion
///
/// Verifies that thinking/reasoning messages (marked with `is_thinking: true`)
/// are NOT included in the generated session file, as Claude Code session files
/// typically exclude internal reasoning blocks.
#[test]
fn e2e_claude_session_writer_thinking_exclusion() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_thinking_exclusion");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_timeline_with_thinking(temp_dir.path());

    // Timeline has 5 events: 2 thinking (excluded) + 2 regular + 1 tool (-> 2 entries)
    // Expected entries: 2 regular messages + 2 tool entries (tool_use + tool_result) = 4

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session entries");

    // Verify thinking messages are not in the output
    for (i, entry) in entries.iter().enumerate() {
        if let serde_json::Value::Array(blocks) = &entry.message.content {
            for block in blocks {
                if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                    assert!(
                        !text.contains("step by step"),
                        "Entry {} should not contain thinking content: '{}'",
                        i,
                        text
                    );
                    assert!(
                        !text.contains("best approach"),
                        "Entry {} should not contain thinking content: '{}'",
                        i,
                        text
                    );
                }
            }
        }
    }

    // Verify regular messages ARE present
    let has_understand = entries.iter().any(|e| {
        if let serde_json::Value::Array(blocks) = &e.message.content {
            blocks.iter().any(|b| {
                b.get("text")
                    .and_then(|v| v.as_str())
                    .map(|t| t.contains("I understand what you need"))
                    .unwrap_or(false)
            })
        } else {
            false
        }
    });

    let has_done = entries.iter().any(|e| {
        if let serde_json::Value::Array(blocks) = &e.message.content {
            blocks.iter().any(|b| {
                b.get("text")
                    .and_then(|v| v.as_str())
                    .map(|t| t.contains("Done!"))
                    .unwrap_or(false)
            })
        } else {
            false
        }
    });

    assert!(
        has_understand,
        "Session should contain 'I understand what you need' message"
    );
    assert!(has_done, "Session should contain 'Done!' message");

    tracing::info!(
        "Thinking exclusion validated: {} entries (thinking messages excluded)",
        entries.len()
    );
}

/// E2E Test: Session Metadata Preservation
///
/// Verifies that session metadata is correctly preserved across all entries:
///
/// - Session ID is consistent
/// - CWD (current working directory) is correct
/// - Git branch is preserved when set
/// - Version is set correctly
/// - User type is "external"
/// - isSidechain is false for linear conversations
#[test]
fn e2e_claude_session_writer_metadata_preservation() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_metadata_preservation");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session entries");

    // Collect unique values for verification
    let session_ids: HashSet<&String> = entries.iter().map(|e| &e.session_id).collect();
    let cwds: HashSet<&String> = entries.iter().map(|e| &e.cwd).collect();
    let versions: HashSet<&String> = entries.iter().map(|e| &e.version).collect();

    // All entries should have the same session ID
    assert_eq!(
        session_ids.len(),
        1,
        "All entries should have the same session ID. Found: {:?}",
        session_ids
    );

    // All entries should have the same CWD
    assert_eq!(
        cwds.len(),
        1,
        "All entries should have the same CWD. Found: {:?}",
        cwds
    );

    // All entries should have the same version
    assert_eq!(
        versions.len(),
        1,
        "All entries should have the same version. Found: {:?}",
        versions
    );

    // Verify expected values
    let expected_session_id = "e2e-structural-match-session";
    let expected_cwd = temp_dir.path().to_string_lossy().to_string();

    for (i, entry) in entries.iter().enumerate() {
        assert_eq!(
            entry.session_id, expected_session_id,
            "Entry {} session_id mismatch",
            i
        );

        assert_eq!(entry.cwd, expected_cwd, "Entry {} cwd mismatch", i);

        assert_eq!(entry.version, "2.0.15", "Entry {} version mismatch", i);

        assert_eq!(
            entry.user_type, "external",
            "Entry {} user_type should be 'external'",
            i
        );

        assert!(
            !entry.is_sidechain,
            "Entry {} isSidechain should be false for linear conversation",
            i
        );

        // Git branch should be present and correct
        assert_eq!(
            entry.git_branch,
            Some("main".to_string()),
            "Entry {} should have git_branch: 'main'",
            i
        );
    }

    tracing::info!(
        "Metadata preservation validated for {} entries",
        entries.len()
    );
}

/// E2E Test: Tool Result Error Flag
///
/// Verifies that tool results correctly indicate error status:
///
/// - `is_error: false` for successful tool executions
/// - `is_error: true` for failed tool executions
#[test]
fn e2e_claude_session_writer_tool_error_flag() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_tool_error_flag");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session entries");

    let mut success_count = 0;
    let mut error_count = 0;

    for entry in &entries {
        if is_tool_result_entry(entry) {
            if let serde_json::Value::Array(blocks) = &entry.message.content {
                for block in blocks {
                    if block.get("type").and_then(|v| v.as_str()) == Some("tool_result") {
                        let is_error =
                            block.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
                        let content_str =
                            block.get("content").and_then(|v| v.as_str()).unwrap_or("");

                        if is_error {
                            error_count += 1;
                            assert!(
                                content_str.contains("ENOENT") || content_str.contains("error"),
                                "Error tool result should contain error message"
                            );
                        } else {
                            success_count += 1;
                        }
                    }
                }
            }
        }
    }

    // Comprehensive timeline has 2 successful tools (Read, Write) and 1 error (Read nonexistent)
    assert_eq!(
        success_count, 2,
        "Should have exactly 2 successful tool results, got {}",
        success_count
    );
    assert_eq!(
        error_count, 1,
        "Should have exactly 1 error tool result, got {}",
        error_count
    );

    tracing::info!(
        "Tool error flag validated: {} success, {} error",
        success_count,
        error_count
    );
}

/// E2E Test: Trim Session File
///
/// Verifies that trim_session_file correctly truncates a session file
/// to a specified event boundary.
#[test]
fn e2e_claude_session_writer_trim_session() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_trim_session");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    // Generate full session
    let full_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate full session file");

    let full_entries =
        parse_session_entries(&full_content.bytes).expect("Failed to parse full session");

    // Write to temp file
    let session_file = temp_dir.path().join("session.jsonl");
    std::fs::write(&session_file, &full_content.bytes).expect("Failed to write session file");

    // Trim to the first 4 observed events:
    // assistant message, tool pair, assistant message, tool pair.
    let trimmed_content = writer
        .trim_session_file(&session_file, 4, &timeline)
        .expect("Failed to trim session file");

    let trimmed_entries =
        parse_session_entries(&trimmed_content.bytes).expect("Failed to parse trimmed session");

    assert_eq!(
        trimmed_entries.len(),
        6,
        "Trimmed session should preserve complete tool_use/tool_result pairs"
    );

    // Verify trimmed entries match the corresponding prefix of the full session.
    for i in 0..trimmed_entries.len() {
        assert_eq!(
            trimmed_entries[i].uuid, full_entries[i].uuid,
            "Entry {} UUID should match",
            i
        );
        assert_eq!(
            trimmed_entries[i].entry_type, full_entries[i].entry_type,
            "Entry {} type should match",
            i
        );
    }

    // Verify checksum is valid
    assert!(
        trimmed_content.verify_checksum(),
        "Trimmed content checksum should be valid"
    );

    tracing::info!(
        "Trim session validated: {} -> {} entries",
        full_entries.len(),
        trimmed_entries.len()
    );
}

/// E2E Test: Inject Message
///
/// Verifies that inject_message correctly appends a user message to the session
/// with proper UUID threading.
#[test]
fn e2e_claude_session_writer_inject_message() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_inject_message");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    // Generate session
    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let original_entries =
        parse_session_entries(&content.bytes).expect("Failed to parse original session");
    let original_len = original_entries.len();
    let last_uuid = original_entries.last().unwrap().uuid.clone();

    // Inject a user message
    let injected_text = "Please continue with the next step.";
    writer
        .inject_message(&mut content, injected_text)
        .expect("Failed to inject message");

    let new_entries =
        parse_session_entries(&content.bytes).expect("Failed to parse updated session");

    // Verify one new entry was added
    assert_eq!(
        new_entries.len(),
        original_len + 1,
        "Should have one more entry after injection"
    );

    // Verify the injected entry
    let injected = new_entries.last().unwrap();

    assert_eq!(
        injected.entry_type, "user",
        "Injected entry should be 'user' type"
    );

    assert_eq!(
        injected.message.role, "user",
        "Injected message role should be 'user'"
    );

    // Verify parent UUID points to previous entry
    assert_eq!(
        injected.parent_uuid,
        Some(last_uuid),
        "Injected entry parentUuid should point to previous entry"
    );

    // Verify content is the injected text
    if let serde_json::Value::String(text) = &injected.message.content {
        assert_eq!(text, injected_text, "Injected content should match");
    } else {
        panic!("Injected user message content should be a string");
    }

    // Verify checksum is valid
    assert!(
        content.verify_checksum(),
        "Updated content checksum should be valid"
    );

    tracing::info!(
        "Inject message validated: {} -> {} entries",
        original_len,
        new_entries.len()
    );
}

/// E2E Test: Empty Session Generation
///
/// Verifies that generating a session with zero events produces an empty,
/// valid session file.
#[test]
fn e2e_claude_session_writer_empty_session() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_empty_session");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    // Generate empty session
    let content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    assert!(content.is_empty(), "Empty session should have no content");
    assert!(
        content.verify_checksum(),
        "Empty session checksum should be valid"
    );

    tracing::info!("Empty session generation validated");
}

/// E2E Test: Out of Bounds Error
///
/// Verifies that requesting more events than available in the timeline
/// results in an error.
#[test]
fn e2e_claude_session_writer_out_of_bounds() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_out_of_bounds");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    // Request more events than available
    let result = writer.generate_session_file(&timeline, 100, &timeline.session);

    assert!(
        result.is_err(),
        "Should error when event index is out of bounds"
    );

    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("out of bounds"),
        "Error message should mention 'out of bounds'"
    );

    tracing::info!("Out of bounds error handling validated");
}

/// E2E Test: Session File Round-Trip
///
/// Verifies that a generated session file can be round-tripped:
/// generate -> parse -> verify structure
#[test]
fn e2e_claude_session_writer_round_trip() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_round_trip");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    // Generate session
    let original_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    // Write to file
    let session_file = temp_dir.path().join("round_trip.jsonl");
    std::fs::write(&session_file, &original_content.bytes).expect("Failed to write session file");

    // Read back
    let read_bytes = std::fs::read(&session_file).expect("Failed to read session file");

    // Parse both
    let original_entries =
        parse_session_entries(&original_content.bytes).expect("Failed to parse original");
    let read_entries = parse_session_entries(&read_bytes).expect("Failed to parse read");

    // Compare
    assert_eq!(
        original_entries.len(),
        read_entries.len(),
        "Entry counts should match"
    );

    for (i, (orig, read)) in original_entries.iter().zip(read_entries.iter()).enumerate() {
        assert_eq!(orig.uuid, read.uuid, "Entry {} UUID mismatch", i);
        assert_eq!(
            orig.entry_type, read.entry_type,
            "Entry {} type mismatch",
            i
        );
        assert_eq!(
            orig.session_id, read.session_id,
            "Entry {} session_id mismatch",
            i
        );
        assert_eq!(
            orig.timestamp, read.timestamp,
            "Entry {} timestamp mismatch",
            i
        );
    }

    tracing::info!(
        "Round-trip validated for {} entries",
        original_entries.len()
    );
}

/// E2E Test: Inject Message into Empty Session
///
/// Verifies that inject_message works correctly on an empty session,
/// creating the first entry with no parent UUID.
#[test]
fn e2e_claude_session_writer_inject_into_empty() {
    init_logging();
    tracing::info!("Test: e2e_claude_session_writer_inject_into_empty");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_comprehensive_timeline(temp_dir.path());

    // Generate empty session
    let mut content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    assert!(content.is_empty(), "Initial session should be empty");

    // Inject first message
    writer
        .inject_message(&mut content, "First message in empty session")
        .expect("Failed to inject into empty session");

    let entries = parse_session_entries(&content.bytes).expect("Failed to parse session");

    assert_eq!(entries.len(), 1, "Should have exactly one entry");

    let first = &entries[0];
    assert_eq!(first.entry_type, "user", "First entry should be 'user'");
    assert!(
        first.parent_uuid.is_none(),
        "First entry should have no parent UUID"
    );

    if let serde_json::Value::String(text) = &first.message.content {
        assert_eq!(text, "First message in empty session");
    } else {
        panic!("Message content should be a string");
    }

    tracing::info!("Inject into empty session validated");
}
