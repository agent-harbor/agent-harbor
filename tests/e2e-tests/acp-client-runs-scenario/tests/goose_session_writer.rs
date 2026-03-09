// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Structural Validation Tests for GooseSessionWriter (M8)
//!
//! This module provides comprehensive structural validation tests that verify
//! GooseSessionWriter produces valid Goose session files conforming to the JSONL
//! format used by the Goose project.
//!
//! # Test Coverage
//!
//! 1. **Header Format**: Validates working_dir, description, message_count, total_tokens,
//!    model, provider, session_id, created fields
//! 2. **Message Format**: Verifies role (user/assistant), content blocks, created timestamp
//! 3. **Content Block Types**: Tests text, toolRequest, toolResponse structures
//! 4. **Tool ID Format**: Validates tc_ prefix and uniqueness
//! 5. **Timestamp Format**: Unix timestamp as float (seconds since epoch)
//! 6. **JSONL Format**: Each line is valid, self-contained JSON with newline separator
//! 7. **Storage Path Pattern**: ~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
//! 8. **Trim and Inject Functionality**: Session modification operations
//!
//! # Goose Session File Format Reference
//!
//! Each Goose session file is JSONL format where:
//! - Line 1: Header with session metadata
//! - Lines 2+: Message entries
//!
//! ## Header Structure
//!
//! ```json
//! {
//!   "working_dir": "/home/user/project",
//!   "description": "Session started at 2025-06-25",
//!   "message_count": 12,
//!   "total_tokens": 4523,
//!   "model": "claude-3-5-sonnet-20241022",
//!   "provider": "anthropic",
//!   "session_id": "abc123-def456",
//!   "created": 1719324750.123
//! }
//! ```
//!
//! ## Message Structure
//!
//! ```json
//! {
//!   "role": "assistant",
//!   "content": [
//!     {"type": "text", "text": "I'll help you with that."},
//!     {"type": "toolRequest", "id": "tc_001", "tool_name": "developer__shell", "arguments": {"command": "ls -la"}}
//!   ],
//!   "created": 1719324752.0
//! }
//! ```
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
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use tempfile::TempDir;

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
// Test Data Structures for Parsing Goose Session Format
// ============================================================================

/// Parsed Goose session header for structural validation.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParsedGooseHeader {
    /// Working directory at session start
    pub working_dir: String,
    /// Human-readable session description
    pub description: String,
    /// Number of messages in the session
    pub message_count: usize,
    /// Total tokens used in the session
    pub total_tokens: u64,
    /// Model identifier
    pub model: String,
    /// Provider identifier
    pub provider: String,
    /// Unique session identifier
    pub session_id: String,
    /// Unix timestamp as float
    pub created: f64,
}

/// Parsed Goose message for structural validation.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParsedGooseMessage {
    /// Message role: "user" or "assistant"
    pub role: String,
    /// Content blocks
    pub content: Vec<serde_json::Value>,
    /// Unix timestamp as float
    pub created: f64,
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
// Parsing Utilities
// ============================================================================

/// Parse a JSONL session file into header and messages.
fn parse_goose_session(
    content: &[u8],
) -> anyhow::Result<(ParsedGooseHeader, Vec<ParsedGooseMessage>)> {
    let content_str = std::str::from_utf8(content)?;
    let mut lines = content_str.lines();

    // Parse header (first line)
    let header_line = lines.next().ok_or_else(|| anyhow::anyhow!("Empty session file"))?;
    let header: ParsedGooseHeader = serde_json::from_str(header_line)
        .map_err(|e| anyhow::anyhow!("Failed to parse header: {}", e))?;

    // Parse messages (remaining lines)
    let mut messages = Vec::new();
    for (line_num, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let message: ParsedGooseMessage = serde_json::from_str(line).map_err(|e| {
            anyhow::anyhow!("Failed to parse message at line {}: {}", line_num + 2, e)
        })?;
        messages.push(message);
    }

    Ok((header, messages))
}

/// Extract tool request IDs from content blocks.
fn extract_tool_request_ids(content: &[serde_json::Value]) -> Vec<String> {
    content
        .iter()
        .filter_map(|block| {
            if block.get("type")?.as_str()? == "toolRequest" {
                block.get("id")?.as_str().map(String::from)
            } else {
                None
            }
        })
        .collect()
}

/// Extract tool response IDs from content blocks.
fn extract_tool_response_ids(content: &[serde_json::Value]) -> Vec<String> {
    content
        .iter()
        .filter_map(|block| {
            if block.get("type")?.as_str()? == "toolResponse" {
                block.get("id")?.as_str().map(String::from)
            } else {
                None
            }
        })
        .collect()
}

// ============================================================================
// E2E Test: Header Format Validation
// ============================================================================

/// Validates Goose session header line format.
///
/// Verification requirements:
/// - Header is valid JSON with all required fields
/// - working_dir matches session metadata
/// - session_id matches session metadata
/// - model and provider are populated
/// - created is a Unix timestamp float
/// - message_count reflects actual messages
#[test]
fn e2e_goose_session_header_format() {
    init_logging();
    tracing::info!("Test: e2e_goose_session_header_format");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (header, _) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Verify working directory
    assert_eq!(
        header.working_dir,
        temp_dir.path().to_string_lossy().to_string(),
        "working_dir should match session metadata"
    );

    // Verify session ID
    assert_eq!(
        header.session_id, "goose-e2e-test-session-001",
        "session_id should match"
    );

    // Verify model and provider
    assert_eq!(
        header.model, "claude-3-5-sonnet-20241022",
        "model should match"
    );
    assert_eq!(header.provider, "anthropic", "provider should match");

    // Verify description format
    assert!(
        header.description.starts_with("Session started at"),
        "description should start with 'Session started at'"
    );

    // Verify created timestamp is a valid Unix timestamp
    assert!(
        header.created > 1_700_000_000.0,
        "created should be a recent Unix timestamp"
    );
    assert!(
        header.created < 2_000_000_000.0,
        "created should be a reasonable Unix timestamp"
    );

    tracing::info!(
        "Header format validated: session_id={}, model={}",
        header.session_id,
        header.model
    );
}

/// Validates header message_count matches actual message count.
#[test]
fn e2e_goose_header_message_count_accuracy() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (header, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    assert_eq!(
        header.message_count,
        messages.len(),
        "Header message_count should match actual message count"
    );

    tracing::info!(
        "Message count validated: header={}, actual={}",
        header.message_count,
        messages.len()
    );
}

// ============================================================================
// E2E Test: JSONL Format Validation
// ============================================================================

/// Validates that each line is valid, self-contained JSON.
#[test]
fn e2e_goose_jsonl_format_correctness() {
    init_logging();
    tracing::info!("Test: e2e_goose_jsonl_format_correctness");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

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

    for (line_num, line) in content_str.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }

        // Each line must be valid JSON
        let _: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("Line {} is not valid JSON: {}", line_num + 1, e));

        // No embedded newlines (already implicitly verified by successful parsing)
        assert!(
            !line.contains('\n'),
            "Line {} contains embedded newlines",
            line_num + 1
        );
    }

    let line_count = content_str.lines().count();
    tracing::info!("JSONL format validated: {} lines", line_count);
}

/// Validates that content ends with exactly one newline after the last entry.
#[test]
fn e2e_goose_jsonl_trailing_newline() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let content_str = content.as_str().expect("Content should be valid UTF-8");

    // Each line should end with \n
    assert!(
        content_str.ends_with('\n'),
        "Content should end with newline"
    );

    // No double newlines at the end
    assert!(
        !content_str.ends_with("\n\n"),
        "Content should not end with double newline"
    );
}

// ============================================================================
// E2E Test: Message Role Validation
// ============================================================================

/// Validates that message roles are correctly set.
#[test]
fn e2e_goose_message_roles() {
    init_logging();
    tracing::info!("Test: e2e_goose_message_roles");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // All messages from agent should have "assistant" role
    // (Tool requests/responses are also assistant messages in Goose format)
    for (i, msg) in messages.iter().enumerate() {
        assert!(
            msg.role == "user" || msg.role == "assistant",
            "Message {} has invalid role: '{}'",
            i,
            msg.role
        );
    }

    // In our test timeline, all messages should be "assistant" (from agent)
    let assistant_count = messages.iter().filter(|m| m.role == "assistant").count();
    assert!(assistant_count > 0, "Should have assistant messages");

    tracing::info!("Message roles validated: {} total messages", messages.len());
}

// ============================================================================
// E2E Test: Content Block Types Validation
// ============================================================================

/// Validates text content block structure.
#[test]
fn e2e_goose_text_content_block() {
    init_logging();
    tracing::info!("Test: e2e_goose_text_content_block");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Find a text-only message (first message is agent greeting)
    let text_message = &messages[0];
    assert_eq!(
        text_message.content.len(),
        1,
        "First message should have 1 content block"
    );

    let text_block = &text_message.content[0];
    assert_eq!(
        text_block.get("type").and_then(|v| v.as_str()),
        Some("text"),
        "Content block type should be 'text'"
    );
    assert!(
        text_block.get("text").is_some(),
        "Text block should have 'text' field"
    );
    assert_eq!(
        text_block.get("text").and_then(|v| v.as_str()),
        Some("I'll help you analyze this codebase."),
        "Text content should match"
    );

    tracing::info!("Text content block validated");
}

/// Validates toolRequest content block structure.
#[test]
fn e2e_goose_tool_request_content_block() {
    init_logging();
    tracing::info!("Test: e2e_goose_tool_request_content_block");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Find a tool request message (second message is Bash tool execution)
    let tool_request_msg = &messages[1];
    let tool_request = &tool_request_msg.content[0];

    // Verify structure
    assert_eq!(
        tool_request.get("type").and_then(|v| v.as_str()),
        Some("toolRequest"),
        "Content block type should be 'toolRequest'"
    );

    // Verify id format (tc_...)
    let id = tool_request
        .get("id")
        .and_then(|v| v.as_str())
        .expect("toolRequest should have id");
    assert!(
        id.starts_with("tc_"),
        "Tool request id should start with 'tc_', got: {}",
        id
    );

    // Verify tool_name (Bash -> developer__shell)
    assert_eq!(
        tool_request.get("tool_name").and_then(|v| v.as_str()),
        Some("developer__shell"),
        "Bash should map to developer__shell"
    );

    // Verify arguments
    assert!(
        tool_request.get("arguments").is_some(),
        "toolRequest should have arguments"
    );
    let args = tool_request.get("arguments").unwrap();
    assert!(
        args.get("command").is_some(),
        "Arguments should have 'command' field"
    );

    tracing::info!("Tool request content block validated: id={}", id);
}

/// Validates toolResponse content block structure.
#[test]
fn e2e_goose_tool_response_content_block() {
    init_logging();
    tracing::info!("Test: e2e_goose_tool_response_content_block");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Find a tool response message (third message is the response to Bash)
    let tool_response_msg = &messages[2];
    let tool_response = &tool_response_msg.content[0];

    // Verify structure
    assert_eq!(
        tool_response.get("type").and_then(|v| v.as_str()),
        Some("toolResponse"),
        "Content block type should be 'toolResponse'"
    );

    // Verify id format
    let id = tool_response
        .get("id")
        .and_then(|v| v.as_str())
        .expect("toolResponse should have id");
    assert!(
        id.starts_with("tc_"),
        "Tool response id should start with 'tc_'"
    );

    // Verify tool_name
    assert_eq!(
        tool_response.get("tool_name").and_then(|v| v.as_str()),
        Some("developer__shell"),
        "Tool response should have matching tool_name"
    );

    // Verify content
    assert!(
        tool_response.get("content").is_some(),
        "toolResponse should have content"
    );
    let response_content = tool_response.get("content").and_then(|v| v.as_str()).unwrap();
    assert!(
        response_content.contains("main.rs"),
        "Tool response content should contain expected output"
    );

    tracing::info!("Tool response content block validated");
}

// ============================================================================
// E2E Test: Tool ID Pairing Validation
// ============================================================================

/// Validates that tool request and response IDs match within the same tool execution.
#[test]
fn e2e_goose_tool_id_pairing() {
    init_logging();
    tracing::info!("Test: e2e_goose_tool_id_pairing");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Collect all tool request and response IDs
    let mut request_ids: Vec<(usize, String)> = Vec::new();
    let mut response_ids: Vec<(usize, String)> = Vec::new();

    for (i, msg) in messages.iter().enumerate() {
        for id in extract_tool_request_ids(&msg.content) {
            request_ids.push((i, id));
        }
        for id in extract_tool_response_ids(&msg.content) {
            response_ids.push((i, id));
        }
    }

    // Each response should immediately follow its request
    assert_eq!(
        request_ids.len(),
        response_ids.len(),
        "Number of tool requests and responses should match"
    );

    for ((req_idx, req_id), (resp_idx, resp_id)) in request_ids.iter().zip(response_ids.iter()) {
        assert_eq!(
            *resp_idx,
            req_idx + 1,
            "Tool response should immediately follow request"
        );
        assert_eq!(
            req_id, resp_id,
            "Tool request and response IDs should match"
        );
    }

    tracing::info!("Tool ID pairing validated: {} pairs", request_ids.len());
}

/// Validates that all tool IDs are unique.
#[test]
fn e2e_goose_tool_id_uniqueness() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Collect all tool request IDs (responses use the same ID)
    let mut all_ids: Vec<String> = Vec::new();
    for msg in &messages {
        all_ids.extend(extract_tool_request_ids(&msg.content));
    }

    let unique_ids: HashSet<&String> = all_ids.iter().collect();
    assert_eq!(
        all_ids.len(),
        unique_ids.len(),
        "All tool IDs should be unique"
    );

    tracing::info!(
        "Tool ID uniqueness validated: {} unique IDs",
        unique_ids.len()
    );
}

// ============================================================================
// E2E Test: Tool Name Mapping Validation
// ============================================================================

/// Validates Bash tool maps to developer__shell.
#[test]
fn e2e_goose_bash_to_developer_shell_mapping() {
    init_logging();
    tracing::info!("Test: e2e_goose_bash_to_developer_shell_mapping");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Find Bash tool executions
    let shell_calls: Vec<_> = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("toolRequest"))
        .filter(|b| b.get("tool_name").and_then(|v| v.as_str()) == Some("developer__shell"))
        .collect();

    // We have 2 Bash executions in the timeline
    assert!(
        shell_calls.len() >= 2,
        "Should have at least 2 developer__shell calls"
    );

    tracing::info!("Bash to developer__shell mapping validated");
}

/// Validates file-related tools map to developer__text_editor.
#[test]
fn e2e_goose_file_tools_to_text_editor_mapping() {
    init_logging();
    tracing::info!("Test: e2e_goose_file_tools_to_text_editor_mapping");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_multi_tool_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Count tool requests with developer__text_editor
    let text_editor_calls: Vec<_> = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("toolRequest"))
        .filter(|b| b.get("tool_name").and_then(|v| v.as_str()) == Some("developer__text_editor"))
        .collect();

    // All 5 file tools (Read, Write, Edit, Grep, Glob) should map to developer__text_editor
    assert_eq!(
        text_editor_calls.len(),
        5,
        "All 5 file tools should map to developer__text_editor"
    );

    tracing::info!("File tools to developer__text_editor mapping validated");
}

// ============================================================================
// E2E Test: Timestamp Validation
// ============================================================================

/// Validates message timestamps are Unix floats.
///
/// Note: Timestamps may not be strictly monotonic because tool responses use
/// `completed_at` which can be very close to `started_at` for fast tool executions.
/// We only verify timestamps are valid Unix timestamps in a reasonable range.
#[test]
fn e2e_goose_timestamp_format_and_order() {
    init_logging();
    tracing::info!("Test: e2e_goose_timestamp_format_and_order");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (header, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Verify header timestamp
    assert!(
        header.created > 1_700_000_000.0,
        "Header created should be valid Unix timestamp"
    );

    // Verify message timestamps are valid
    for (i, msg) in messages.iter().enumerate() {
        assert!(
            msg.created > 1_700_000_000.0,
            "Message {} created timestamp should be valid (after 2023)",
            i
        );
        assert!(
            msg.created < 2_100_000_000.0,
            "Message {} created timestamp should be reasonable (before 2036)",
            i
        );
    }

    // Verify overall timestamp progression: first timestamp should be <= last timestamp
    if messages.len() >= 2 {
        let first = messages.first().unwrap().created;
        let last = messages.last().unwrap().created;
        assert!(
            last >= first,
            "Last message timestamp should be >= first: first={}, last={}",
            first,
            last
        );
    }

    tracing::info!("Timestamps validated for {} messages", messages.len());
}

// ============================================================================
// E2E Test: Thinking Messages Exclusion
// ============================================================================

/// Validates that thinking messages are not included in the output.
#[test]
fn e2e_goose_thinking_messages_excluded() {
    init_logging();
    tracing::info!("Test: e2e_goose_thinking_messages_excluded");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_goose_timeline_with_thinking(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Verify thinking message content is not present
    for msg in &messages {
        for block in &msg.content {
            if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                assert!(
                    !text.contains("step by step"),
                    "Thinking content should not be present"
                );
            }
        }
    }

    // Verify regular message IS present
    let has_regular = messages.iter().any(|m| {
        m.content.iter().any(|b| {
            b.get("text")
                .and_then(|v| v.as_str())
                .map(|t| t.contains("I understand"))
                .unwrap_or(false)
        })
    });
    assert!(has_regular, "Regular message should be present");

    // Timeline has 3 events: 1 thinking (excluded) + 1 regular + 1 tool (->2 messages)
    // Expected: 1 + 2 = 3 messages
    assert_eq!(
        messages.len(),
        3,
        "Should have 3 messages (thinking excluded)"
    );

    tracing::info!("Thinking exclusion validated");
}

// ============================================================================
// E2E Test: Storage Path Pattern
// ============================================================================

/// Validates storage path pattern matches ~/.local/share/goose/sessions/.
#[test]
fn e2e_goose_storage_path_pattern() {
    init_logging();
    tracing::info!("Test: e2e_goose_storage_path_pattern");

    let writer = GooseSessionWriter::new();

    let pattern = writer.storage_pattern(Path::new("/home/user/project"));
    // Use forward-slash normalization for cross-platform comparison
    let pattern_str = pattern.to_string_lossy().replace('\\', "/");

    assert!(
        pattern_str.ends_with(".local/share/goose/sessions"),
        "Storage pattern should end with '.local/share/goose/sessions', got: {}",
        pattern_str
    );

    // Verify file extension
    assert_eq!(
        writer.file_extension(),
        "jsonl",
        "File extension should be 'jsonl'"
    );

    // Verify agent type
    assert_eq!(
        writer.agent_type(),
        AgentType::Goose,
        "Agent type should be Goose"
    );

    tracing::info!("Storage path pattern validated");
}

// ============================================================================
// E2E Test: Trim Functionality
// ============================================================================

/// Validates trim_session_file correctly truncates a session.
#[test]
fn e2e_goose_trim_session_file() {
    init_logging();
    tracing::info!("Test: e2e_goose_trim_session_file");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    // Generate full session
    let full_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate full session");

    let (_, full_messages) =
        parse_goose_session(&full_content.bytes).expect("Failed to parse full session");

    // Write to temp file
    let session_file = temp_dir.path().join("session.jsonl");
    std::fs::write(&session_file, &full_content.bytes).expect("Failed to write session file");

    // Trim to first 3 messages
    let trimmed = writer
        .trim_session_file(&session_file, 3, &timeline)
        .expect("Failed to trim session");

    let (trimmed_header, trimmed_messages) =
        parse_goose_session(&trimmed.bytes).expect("Failed to parse trimmed session");

    // Verify message count
    assert_eq!(
        trimmed_messages.len(),
        3,
        "Trimmed session should have 3 messages"
    );

    // Verify header message_count is updated
    assert_eq!(
        trimmed_header.message_count, 3,
        "Header message_count should be updated"
    );

    // Verify first 3 messages match
    for i in 0..3 {
        assert_eq!(
            trimmed_messages[i].role, full_messages[i].role,
            "Message {} role should match",
            i
        );
    }

    // Verify checksum
    assert!(
        trimmed.verify_checksum(),
        "Trimmed checksum should be valid"
    );

    tracing::info!(
        "Trim session validated: {} -> {} messages",
        full_messages.len(),
        trimmed_messages.len()
    );
}

/// Validates trimming with more entries than available gracefully handles the case.
#[test]
fn e2e_goose_trim_fewer_than_requested() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    // Generate session with only 2 events
    let partial = writer
        .generate_session_file(&timeline, 2, &timeline.session)
        .expect("Failed to generate partial session");

    let session_file = temp_dir.path().join("session.jsonl");
    std::fs::write(&session_file, &partial.bytes).expect("Failed to write session file");

    // Request trim to 10 (more than available)
    let trimmed = writer
        .trim_session_file(&session_file, 10, &timeline)
        .expect("Should handle gracefully");

    let (_, trimmed_messages) =
        parse_goose_session(&trimmed.bytes).expect("Failed to parse trimmed session");

    // Should return what's available, not error
    assert!(
        trimmed_messages.len() <= 10,
        "Should have at most 10 messages"
    );
}

// ============================================================================
// E2E Test: Inject Message Functionality
// ============================================================================

/// Validates inject_message correctly appends a user message.
#[test]
fn e2e_goose_inject_user_message() {
    init_logging();
    tracing::info!("Test: e2e_goose_inject_user_message");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let (_, original_messages) =
        parse_goose_session(&content.bytes).expect("Failed to parse original session");
    let original_len = original_messages.len();
    let original_checksum = content.checksum.clone();

    // Inject user message
    let injected_text = "Please continue with the analysis.";
    writer
        .inject_message(&mut content, injected_text)
        .expect("Failed to inject message");

    // Verify checksum changed
    assert_ne!(
        content.checksum, original_checksum,
        "Checksum should change"
    );
    assert!(content.verify_checksum(), "New checksum should be valid");

    let (_, new_messages) =
        parse_goose_session(&content.bytes).expect("Failed to parse updated session");

    // Verify message count increased
    assert_eq!(
        new_messages.len(),
        original_len + 1,
        "Should have one more message"
    );

    // Verify injected message
    let injected = new_messages.last().unwrap();
    assert_eq!(
        injected.role, "user",
        "Injected message should have role 'user'"
    );
    assert_eq!(injected.content.len(), 1, "Should have one content block");

    let text = injected.content[0].get("text").and_then(|v| v.as_str()).unwrap();
    assert_eq!(text, injected_text, "Injected text should match");

    tracing::info!("Inject message validated");
}

/// Validates multiple message injections.
#[test]
fn e2e_goose_inject_multiple_messages() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let mut content = writer
        .generate_session_file(&timeline, 1, &timeline.session)
        .expect("Failed to generate session");

    let messages = vec!["First follow-up", "Second follow-up", "Third follow-up"];

    for msg in &messages {
        writer.inject_message(&mut content, msg).expect("Failed to inject");
    }

    let (_, result_messages) =
        parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Should have: 1 original + 3 injected = 4 messages
    assert_eq!(result_messages.len(), 4, "Should have 4 messages");

    // Verify injected messages are user messages
    for (i, msg) in result_messages.iter().enumerate().skip(1).take(3) {
        assert_eq!(msg.role, "user", "Injected message {} should be user", i);
    }
}

// ============================================================================
// E2E Test: Empty Session
// ============================================================================

/// Validates generating an empty session (header only).
#[test]
fn e2e_goose_empty_session() {
    init_logging();
    tracing::info!("Test: e2e_goose_empty_session");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    let content_str = content.as_str().expect("Content should be valid UTF-8");
    let lines: Vec<&str> = content_str.lines().collect();

    // Should have exactly 1 line (header only)
    assert_eq!(lines.len(), 1, "Empty session should have only header");

    // Verify it's a valid header
    let header: ParsedGooseHeader = serde_json::from_str(lines[0]).expect("Should parse as header");
    assert_eq!(header.message_count, 0, "Message count should be 0");

    assert!(content.verify_checksum(), "Checksum should be valid");

    tracing::info!("Empty session validated");
}

// ============================================================================
// E2E Test: Out of Bounds Error
// ============================================================================

/// Validates that out-of-bounds event index returns an error.
#[test]
fn e2e_goose_out_of_bounds_error() {
    init_logging();
    tracing::info!("Test: e2e_goose_out_of_bounds_error");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let result = writer.generate_session_file(&timeline, 100, &timeline.session);

    assert!(result.is_err(), "Should error on out-of-bounds index");
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("out of bounds"),
        "Error should mention 'out of bounds'"
    );

    tracing::info!("Out of bounds error validated");
}

/// Validates trim with nonexistent file returns an error.
#[test]
fn e2e_goose_trim_nonexistent_file_error() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let result =
        writer.trim_session_file(Path::new("/nonexistent/path/session.jsonl"), 5, &timeline);

    assert!(result.is_err(), "Should error for nonexistent file");
}

// ============================================================================
// E2E Test: Round-Trip Validation
// ============================================================================

/// Validates that generated session can be written, read, and parsed identically.
#[test]
fn e2e_goose_round_trip() {
    init_logging();
    tracing::info!("Test: e2e_goose_round_trip");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    // Generate session
    let original = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    // Write to file
    let session_file = temp_dir.path().join("round_trip.jsonl");
    std::fs::write(&session_file, &original.bytes).expect("Failed to write file");

    // Read back
    let read_bytes = std::fs::read(&session_file).expect("Failed to read file");

    // Parse both
    let (orig_header, orig_messages) =
        parse_goose_session(&original.bytes).expect("Failed to parse original");
    let (read_header, read_messages) =
        parse_goose_session(&read_bytes).expect("Failed to parse read");

    // Compare headers
    assert_eq!(
        orig_header.session_id, read_header.session_id,
        "Session ID should match"
    );
    assert_eq!(
        orig_header.message_count, read_header.message_count,
        "Message count should match"
    );

    // Compare messages
    assert_eq!(
        orig_messages.len(),
        read_messages.len(),
        "Message count should match"
    );
    for (i, (orig, read)) in orig_messages.iter().zip(read_messages.iter()).enumerate() {
        assert_eq!(orig.role, read.role, "Message {} role should match", i);
        assert_eq!(
            orig.created, read.created,
            "Message {} created should match",
            i
        );
    }

    tracing::info!("Round-trip validated for {} messages", orig_messages.len());
}

// ============================================================================
// E2E Test: Error Tool Results
// ============================================================================

/// Validates that error tool results are correctly represented.
#[test]
fn e2e_goose_error_tool_result() {
    init_logging();
    tracing::info!("Test: e2e_goose_error_tool_result");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let (_, messages) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Find the error tool response (from "cat /nonexistent/file.txt")
    let error_response = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("toolResponse"))
        .find(|b| {
            b.get("content")
                .and_then(|v| v.as_str())
                .map(|c| c.contains("No such file"))
                .unwrap_or(false)
        });

    assert!(error_response.is_some(), "Should have error tool response");
    let error_content = error_response.unwrap().get("content").and_then(|v| v.as_str()).unwrap();
    assert!(
        error_content.contains("No such file or directory"),
        "Error content should be preserved"
    );

    tracing::info!("Error tool result validated");
}

// ============================================================================
// E2E Test: Default and Clone Implementations
// ============================================================================

/// Validates Default implementation.
#[test]
fn e2e_goose_session_writer_default() {
    let writer: GooseSessionWriter = Default::default();
    assert_eq!(writer.agent_type(), AgentType::Goose);
    assert_eq!(writer.file_extension(), "jsonl");
}

/// Validates Clone implementation.
#[test]
fn e2e_goose_session_writer_clone() {
    let writer1 = GooseSessionWriter::new();
    let writer2 = writer1.clone();

    assert_eq!(writer1.agent_type(), writer2.agent_type());
    assert_eq!(writer1.file_extension(), writer2.file_extension());
}

// ============================================================================
// E2E Test: Metadata Preservation
// ============================================================================

/// Validates that session metadata is correctly preserved in header.
#[test]
fn e2e_goose_metadata_preservation() {
    init_logging();
    tracing::info!("Test: e2e_goose_metadata_preservation");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = GooseSessionWriter::new();
    let timeline = create_comprehensive_goose_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let (header, _) = parse_goose_session(&content.bytes).expect("Failed to parse session");

    // Verify all metadata fields
    assert_eq!(header.session_id, "goose-e2e-test-session-001");
    assert_eq!(
        header.working_dir,
        temp_dir.path().to_string_lossy().to_string()
    );
    assert_eq!(header.model, "claude-3-5-sonnet-20241022");
    assert_eq!(header.provider, "anthropic");
    assert!(header.description.contains("Session started"));

    tracing::info!("Metadata preservation validated");
}
