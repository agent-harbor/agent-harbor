// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Structural Validation Tests for OpenCodeSessionWriter (M8)
//!
//! This module provides comprehensive structural validation tests that verify
//! OpenCodeSessionWriter produces valid OpenCode session files conforming to the JSON
//! format used by the OpenCode project.
//!
//! # Test Coverage
//!
//! 1. **Root Object Structure**: Validates session_id, created_at, updated_at, model, messages, metadata
//! 2. **Message Format**: Verifies role (user/assistant/tool), content, tool_calls, tool_call_id, timestamp
//! 3. **Tool Call Structure**: Tests id, type ("function"), function.name, function.arguments
//! 4. **Tool Call ID Format**: Validates call_ prefix and uniqueness
//! 5. **Timestamp Format**: ISO 8601 format (YYYY-MM-DDTHH:MM:SS.mmmZ)
//! 6. **Metadata Structure**: Validates cwd, agent, provider fields
//! 7. **Storage Path Pattern**: ~/.local/share/opencode/sessions/<session-id>.json
//! 8. **Trim and Inject Functionality**: Session modification operations
//!
//! # OpenCode Session File Format Reference
//!
//! OpenCode session files are single JSON objects with the following structure:
//!
//! ```json
//! {
//!   "session_id": "abc123-def456-ghi789",
//!   "created_at": "2025-09-09T23:36:16.000Z",
//!   "updated_at": "2025-09-10T00:15:32.000Z",
//!   "model": "openai/gpt-4",
//!   "messages": [
//!     {
//!       "role": "user",
//!       "content": "Hello",
//!       "timestamp": "2025-09-09T23:36:16.000Z"
//!     },
//!     {
//!       "role": "assistant",
//!       "content": null,
//!       "timestamp": "2025-09-09T23:36:17.000Z",
//!       "tool_calls": [
//!         {
//!           "id": "call_abc123",
//!           "type": "function",
//!           "function": { "name": "shell", "arguments": "{\"command\":\"ls\"}" }
//!         }
//!       ]
//!     },
//!     {
//!       "role": "tool",
//!       "content": "file1.txt\nfile2.txt",
//!       "tool_call_id": "call_abc123"
//!     }
//!   ],
//!   "metadata": {
//!     "cwd": "/home/user/project",
//!     "agent": "default",
//!     "provider": "openai"
//!   }
//! }
//! ```
//!
//! # References
//!
//! - OpenCode project: https://github.com/opencode-ai/opencode
//! - OpenCodeSessionWriter implementation: crates/ah-agents/src/opencode_session/session_writer.rs

use ah_agents::opencode_session::OpenCodeSessionWriter;
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use chrono::DateTime;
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
// Test Data Structures for Parsing OpenCode Session Format
// ============================================================================

/// Parsed OpenCode session for structural validation.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParsedOpenCodeSession {
    /// Unique session identifier
    pub session_id: String,
    /// Session creation timestamp (ISO 8601)
    pub created_at: String,
    /// Last update timestamp (ISO 8601)
    pub updated_at: String,
    /// Model identifier
    pub model: String,
    /// Array of messages in the session
    pub messages: Vec<ParsedOpenCodeMessage>,
    /// Session metadata
    pub metadata: ParsedOpenCodeMetadata,
}

/// Parsed OpenCode message for structural validation.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParsedOpenCodeMessage {
    /// Message role: "user", "assistant", or "tool"
    pub role: String,
    /// Message content (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Timestamp (ISO 8601, optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Tool calls (optional, for assistant messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ParsedToolCall>>,
    /// Tool call ID (optional, for tool messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// Parsed tool call structure.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParsedToolCall {
    /// Unique identifier for this tool call
    pub id: String,
    /// Type of call (always "function")
    #[serde(rename = "type")]
    pub call_type: String,
    /// Function details
    pub function: ParsedFunction,
}

/// Parsed function details within a tool call.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParsedFunction {
    /// Function/tool name
    pub name: String,
    /// JSON-encoded arguments string
    pub arguments: String,
}

/// Parsed OpenCode metadata.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParsedOpenCodeMetadata {
    /// Current working directory
    pub cwd: String,
    /// Agent identifier
    pub agent: String,
    /// Provider identifier
    pub provider: String,
}

// ============================================================================
// Test Timeline Builders
// ============================================================================

/// Create a comprehensive test timeline with multiple event types.
fn create_comprehensive_opencode_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "opencode-e2e-test-session-001".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("main")
    .with_model("openai/gpt-4")
    .with_provider("openai");

    let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

    // Event 0: Assistant message - greeting
    timeline.push_event(ObservedEvent::new(
        "evt-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you analyze this codebase.".to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Event 1: Bash tool execution (maps to shell)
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

    // Event 2: Read tool execution (maps to read_file)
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
fn create_opencode_timeline_with_thinking(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "opencode-thinking-test".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("openai/gpt-4")
    .with_provider("openai");

    let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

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
fn create_multi_tool_opencode_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "opencode-multi-tool-test".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("openai/gpt-4");

    let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

    // Each tool should map to its OpenCode equivalent
    let tools = [
        ("Bash", "shell"),
        ("Read", "read_file"),
        ("Write", "write_file"),
        ("Edit", "edit_file"),
        ("Grep", "search"),
        ("Glob", "find"),
    ];

    for (i, (tool_name, _)) in tools.iter().enumerate() {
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

/// Parse a JSON session file into a ParsedOpenCodeSession.
fn parse_opencode_session(content: &[u8]) -> anyhow::Result<ParsedOpenCodeSession> {
    let session: ParsedOpenCodeSession = serde_json::from_slice(content)
        .map_err(|e| anyhow::anyhow!("Failed to parse session JSON: {}", e))?;
    Ok(session)
}

/// Extract tool call IDs from messages.
fn extract_tool_call_ids(messages: &[ParsedOpenCodeMessage]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flat_map(|calls| calls.iter().map(|c| c.id.clone()))
        .collect()
}

/// Extract tool_call_id references from tool messages.
fn extract_tool_result_refs(messages: &[ParsedOpenCodeMessage]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.tool_call_id.clone())
        .collect()
}

// ============================================================================
// E2E Test: Root Object Structure Validation
// ============================================================================

/// Validates OpenCode session root object structure.
///
/// Verification requirements:
/// - Root is a valid JSON object
/// - session_id, created_at, updated_at, model fields present
/// - messages array present
/// - metadata object present with required fields
#[test]
fn e2e_opencode_session_root_structure() {
    init_logging();
    tracing::info!("Test: e2e_opencode_session_root_structure");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    // Verify MIME type
    assert_eq!(
        content.mime_type, "application/json",
        "MIME type should be application/json"
    );

    // Parse and validate structure
    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Verify session_id
    assert_eq!(
        session.session_id, "opencode-e2e-test-session-001",
        "session_id should match"
    );

    // Verify model
    assert_eq!(session.model, "openai/gpt-4", "model should match");

    // Verify messages array exists
    assert!(!session.messages.is_empty(), "messages should not be empty");

    // Verify metadata structure
    assert_eq!(
        session.metadata.cwd,
        temp_dir.path().to_string_lossy().to_string(),
        "metadata.cwd should match"
    );
    assert_eq!(
        session.metadata.agent, "default",
        "metadata.agent should be 'default'"
    );
    assert_eq!(
        session.metadata.provider, "openai",
        "metadata.provider should match"
    );

    tracing::info!(
        "Root structure validated: session_id={}",
        session.session_id
    );
}

/// Validates session_id format.
#[test]
fn e2e_opencode_session_id_format() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // session_id should be non-empty
    assert!(
        !session.session_id.is_empty(),
        "session_id should not be empty"
    );

    tracing::info!("Session ID format validated: {}", session.session_id);
}

// ============================================================================
// E2E Test: Timestamp Format Validation
// ============================================================================

/// Validates created_at and updated_at are ISO 8601 format.
#[test]
fn e2e_opencode_timestamp_format() {
    init_logging();
    tracing::info!("Test: e2e_opencode_timestamp_format");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Verify created_at is ISO 8601
    assert!(
        session.created_at.contains("T"),
        "created_at should contain 'T' separator"
    );
    assert!(
        session.created_at.ends_with("Z"),
        "created_at should end with 'Z' for UTC"
    );

    // Parse to verify it's valid RFC 3339
    let parsed_created = DateTime::parse_from_rfc3339(&session.created_at);
    assert!(
        parsed_created.is_ok(),
        "created_at should be valid RFC 3339: {}",
        session.created_at
    );

    // Verify updated_at is ISO 8601
    assert!(
        session.updated_at.contains("T"),
        "updated_at should contain 'T' separator"
    );
    assert!(
        session.updated_at.ends_with("Z"),
        "updated_at should end with 'Z' for UTC"
    );

    let parsed_updated = DateTime::parse_from_rfc3339(&session.updated_at);
    assert!(
        parsed_updated.is_ok(),
        "updated_at should be valid RFC 3339: {}",
        session.updated_at
    );

    tracing::info!(
        "Timestamp format validated: created_at={}, updated_at={}",
        session.created_at,
        session.updated_at
    );
}

/// Validates message timestamps are ISO 8601 format.
#[test]
fn e2e_opencode_message_timestamp_format() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    for (i, msg) in session.messages.iter().enumerate() {
        if let Some(ts) = &msg.timestamp {
            assert!(
                ts.contains("T"),
                "Message {} timestamp should contain 'T': {}",
                i,
                ts
            );
            assert!(
                ts.ends_with("Z"),
                "Message {} timestamp should end with 'Z': {}",
                i,
                ts
            );

            let parsed = DateTime::parse_from_rfc3339(ts);
            assert!(
                parsed.is_ok(),
                "Message {} timestamp should be valid RFC 3339: {}",
                i,
                ts
            );
        }
    }

    tracing::info!("Message timestamps validated");
}

// ============================================================================
// E2E Test: Message Role Validation
// ============================================================================

/// Validates message roles are correctly set.
#[test]
fn e2e_opencode_message_roles() {
    init_logging();
    tracing::info!("Test: e2e_opencode_message_roles");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Count roles
    let mut user_count = 0;
    let mut assistant_count = 0;
    let mut tool_count = 0;

    for msg in &session.messages {
        match msg.role.as_str() {
            "user" => user_count += 1,
            "assistant" => assistant_count += 1,
            "tool" => tool_count += 1,
            other => panic!("Invalid message role: '{}'", other),
        }
    }

    // We should have assistant messages from agent messages
    assert!(assistant_count > 0, "Should have assistant messages");

    // We should have tool messages from tool results
    assert!(tool_count > 0, "Should have tool messages");

    tracing::info!(
        "Message roles validated: user={}, assistant={}, tool={}",
        user_count,
        assistant_count,
        tool_count
    );
}

/// Validates assistant messages with tool_calls have correct structure.
#[test]
fn e2e_opencode_assistant_with_tool_calls() {
    init_logging();
    tracing::info!("Test: e2e_opencode_assistant_with_tool_calls");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Find assistant messages with tool_calls
    let assistant_with_tools: Vec<_> = session
        .messages
        .iter()
        .filter(|m| m.role == "assistant" && m.tool_calls.is_some())
        .collect();

    assert!(
        !assistant_with_tools.is_empty(),
        "Should have assistant messages with tool_calls"
    );

    for msg in assistant_with_tools {
        let tool_calls = msg.tool_calls.as_ref().unwrap();
        assert!(!tool_calls.is_empty(), "tool_calls should not be empty");

        for call in tool_calls {
            // Verify call ID format
            assert!(
                call.id.starts_with("call_"),
                "Tool call ID should start with 'call_': {}",
                call.id
            );

            // Verify type is "function"
            assert_eq!(
                call.call_type, "function",
                "Tool call type should be 'function'"
            );

            // Verify function structure
            assert!(
                !call.function.name.is_empty(),
                "Function name should not be empty"
            );
            // Arguments should be valid JSON string
            let _: serde_json::Value = serde_json::from_str(&call.function.arguments)
                .expect("Function arguments should be valid JSON");
        }
    }

    tracing::info!("Assistant with tool_calls validated");
}

/// Validates tool messages have tool_call_id reference.
#[test]
fn e2e_opencode_tool_message_structure() {
    init_logging();
    tracing::info!("Test: e2e_opencode_tool_message_structure");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Find tool messages
    let tool_messages: Vec<_> = session.messages.iter().filter(|m| m.role == "tool").collect();

    assert!(!tool_messages.is_empty(), "Should have tool messages");

    for msg in tool_messages {
        // tool_call_id must be present
        assert!(
            msg.tool_call_id.is_some(),
            "Tool message must have tool_call_id"
        );

        let tool_call_id = msg.tool_call_id.as_ref().unwrap();
        assert!(
            tool_call_id.starts_with("call_"),
            "tool_call_id should start with 'call_': {}",
            tool_call_id
        );

        // content should be present for tool results
        assert!(msg.content.is_some(), "Tool message should have content");
    }

    tracing::info!("Tool message structure validated");
}

// ============================================================================
// E2E Test: Tool Call ID Pairing Validation
// ============================================================================

/// Validates that tool_call_id references match tool call IDs.
#[test]
fn e2e_opencode_tool_call_id_pairing() {
    init_logging();
    tracing::info!("Test: e2e_opencode_tool_call_id_pairing");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    let call_ids = extract_tool_call_ids(&session.messages);
    let ref_ids = extract_tool_result_refs(&session.messages);

    // Number of calls and references should match
    assert_eq!(
        call_ids.len(),
        ref_ids.len(),
        "Number of tool calls and tool results should match"
    );

    // Each reference should have a matching call
    let call_id_set: HashSet<_> = call_ids.iter().collect();
    for ref_id in &ref_ids {
        assert!(
            call_id_set.contains(ref_id),
            "Tool result references unknown call ID: {}",
            ref_id
        );
    }

    tracing::info!("Tool call ID pairing validated: {} pairs", call_ids.len());
}

/// Validates that all tool call IDs are unique.
#[test]
fn e2e_opencode_tool_call_id_uniqueness() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    let call_ids = extract_tool_call_ids(&session.messages);
    let unique_ids: HashSet<_> = call_ids.iter().collect();

    assert_eq!(
        call_ids.len(),
        unique_ids.len(),
        "All tool call IDs should be unique"
    );

    tracing::info!(
        "Tool call ID uniqueness validated: {} unique IDs",
        unique_ids.len()
    );
}

// ============================================================================
// E2E Test: Tool Name Mapping Validation
// ============================================================================

/// Validates Bash tool maps to "shell".
#[test]
fn e2e_opencode_bash_to_shell_mapping() {
    init_logging();
    tracing::info!("Test: e2e_opencode_bash_to_shell_mapping");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Find shell calls
    let shell_calls: Vec<_> = session
        .messages
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flat_map(|calls| calls.iter())
        .filter(|c| c.function.name == "shell")
        .collect();

    // We have 2 Bash executions in the timeline
    assert!(shell_calls.len() >= 2, "Should have at least 2 shell calls");

    tracing::info!("Bash to shell mapping validated");
}

/// Validates all tool name mappings.
#[test]
fn e2e_opencode_tool_name_mappings() {
    init_logging();
    tracing::info!("Test: e2e_opencode_tool_name_mappings");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_multi_tool_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Collect all tool names
    let tool_names: Vec<_> = session
        .messages
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flat_map(|calls| calls.iter())
        .map(|c| c.function.name.clone())
        .collect();

    // Expected mappings: Bash->shell, Read->read_file, Write->write_file, Edit->edit_file, Grep->search, Glob->find
    let expected = vec![
        "shell",
        "read_file",
        "write_file",
        "edit_file",
        "search",
        "find",
    ];

    for expected_name in &expected {
        assert!(
            tool_names.contains(&expected_name.to_string()),
            "Should have tool named '{}', got: {:?}",
            expected_name,
            tool_names
        );
    }

    tracing::info!("Tool name mappings validated: {:?}", tool_names);
}

// ============================================================================
// E2E Test: Metadata Validation
// ============================================================================

/// Validates metadata structure and content.
#[test]
fn e2e_opencode_metadata_structure() {
    init_logging();
    tracing::info!("Test: e2e_opencode_metadata_structure");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Verify cwd
    assert_eq!(
        session.metadata.cwd,
        temp_dir.path().to_string_lossy().to_string(),
        "metadata.cwd should match working directory"
    );

    // Verify agent
    assert_eq!(
        session.metadata.agent, "default",
        "metadata.agent should be 'default'"
    );

    // Verify provider
    assert_eq!(
        session.metadata.provider, "openai",
        "metadata.provider should match"
    );

    tracing::info!(
        "Metadata validated: cwd={}, agent={}, provider={}",
        session.metadata.cwd,
        session.metadata.agent,
        session.metadata.provider
    );
}

/// Validates provider inference from model name.
#[test]
fn e2e_opencode_provider_inference() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();

    // Test OpenAI model
    let metadata_openai =
        SessionMetadata::new("test-openai".to_string(), temp_dir.path().to_path_buf())
            .with_model("gpt-4-turbo");

    let timeline_openai = ObservedEventTimeline::new(AgentType::OpenCode, metadata_openai.clone());
    let content = writer
        .generate_session_file(&timeline_openai, 0, &timeline_openai.session)
        .expect("Failed to generate session");
    let session: ParsedOpenCodeSession = serde_json::from_slice(&content.bytes).unwrap();
    assert_eq!(
        session.metadata.provider, "openai",
        "GPT model should infer openai provider"
    );

    // Test Anthropic model
    let metadata_anthropic =
        SessionMetadata::new("test-anthropic".to_string(), temp_dir.path().to_path_buf())
            .with_model("claude-3-opus");

    let timeline_anthropic =
        ObservedEventTimeline::new(AgentType::OpenCode, metadata_anthropic.clone());
    let content = writer
        .generate_session_file(&timeline_anthropic, 0, &timeline_anthropic.session)
        .expect("Failed to generate session");
    let session: ParsedOpenCodeSession = serde_json::from_slice(&content.bytes).unwrap();
    assert_eq!(
        session.metadata.provider, "anthropic",
        "Claude model should infer anthropic provider"
    );

    tracing::info!("Provider inference validated");
}

// ============================================================================
// E2E Test: Storage Path Pattern
// ============================================================================

/// Validates storage path pattern matches ~/.local/share/opencode/sessions/.
#[test]
fn e2e_opencode_storage_path_pattern() {
    init_logging();
    tracing::info!("Test: e2e_opencode_storage_path_pattern");

    let writer = OpenCodeSessionWriter::new();

    let pattern = writer.storage_pattern(Path::new("/home/user/project"));
    // Use forward-slash normalization for cross-platform comparison
    let pattern_str = pattern.to_string_lossy().replace('\\', "/");

    assert!(
        pattern_str.ends_with(".local/share/opencode/sessions"),
        "Storage pattern should end with '.local/share/opencode/sessions', got: {}",
        pattern_str
    );

    // Verify file extension
    assert_eq!(
        writer.file_extension(),
        "json",
        "File extension should be 'json'"
    );

    // Verify agent type
    assert_eq!(
        writer.agent_type(),
        AgentType::OpenCode,
        "Agent type should be OpenCode"
    );

    tracing::info!("Storage path pattern validated");
}

// ============================================================================
// E2E Test: Thinking Messages Exclusion
// ============================================================================

/// Validates that thinking messages are not included in the output.
#[test]
fn e2e_opencode_thinking_messages_excluded() {
    init_logging();
    tracing::info!("Test: e2e_opencode_thinking_messages_excluded");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_opencode_timeline_with_thinking(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Verify thinking message content is not present
    for msg in &session.messages {
        if let Some(text) = &msg.content {
            assert!(
                !text.contains("step by step"),
                "Thinking content should not be present"
            );
        }
    }

    // Verify regular message IS present
    let has_regular = session
        .messages
        .iter()
        .any(|m| m.content.as_ref().map(|t| t.contains("I understand")).unwrap_or(false));
    assert!(has_regular, "Regular message should be present");

    // Timeline has 3 events: 1 thinking (excluded) + 1 regular + 1 tool (->2 messages)
    // Expected: 1 + 2 = 3 messages
    assert_eq!(
        session.messages.len(),
        3,
        "Should have 3 messages (thinking excluded)"
    );

    tracing::info!("Thinking exclusion validated");
}

// ============================================================================
// E2E Test: Trim Functionality
// ============================================================================

/// Validates trim_session_file correctly truncates a session.
#[test]
fn e2e_opencode_trim_session_file() {
    init_logging();
    tracing::info!("Test: e2e_opencode_trim_session_file");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    // Generate full session
    let full_content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate full session");

    let full_session =
        parse_opencode_session(&full_content.bytes).expect("Failed to parse full session");

    // Write to temp file
    let session_file = temp_dir.path().join("session.json");
    std::fs::write(&session_file, &full_content.bytes).expect("Failed to write session file");

    // Trim to first 3 messages
    let trimmed = writer
        .trim_session_file(&session_file, 3, &timeline)
        .expect("Failed to trim session");

    let trimmed_session =
        parse_opencode_session(&trimmed.bytes).expect("Failed to parse trimmed session");

    // Verify message count
    assert_eq!(
        trimmed_session.messages.len(),
        3,
        "Trimmed session should have 3 messages"
    );

    // Verify first 3 messages match
    for i in 0..3 {
        assert_eq!(
            trimmed_session.messages[i].role, full_session.messages[i].role,
            "Message {} role should match",
            i
        );
    }

    // Verify checksum
    assert!(
        trimmed.verify_checksum(),
        "Trimmed checksum should be valid"
    );

    // Verify updated_at was updated
    // (Can't assert exact value, but it should be valid ISO 8601)
    assert!(
        trimmed_session.updated_at.contains("T"),
        "updated_at should be ISO 8601"
    );

    tracing::info!(
        "Trim session validated: {} -> {} messages",
        full_session.messages.len(),
        trimmed_session.messages.len()
    );
}

/// Validates trimming with more entries than available gracefully handles the case.
#[test]
fn e2e_opencode_trim_fewer_than_requested() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    // Generate session with only 2 events
    let partial = writer
        .generate_session_file(&timeline, 2, &timeline.session)
        .expect("Failed to generate partial session");

    let session_file = temp_dir.path().join("session.json");
    std::fs::write(&session_file, &partial.bytes).expect("Failed to write session file");

    // Request trim to 10 (more than available)
    let trimmed = writer
        .trim_session_file(&session_file, 10, &timeline)
        .expect("Should handle gracefully");

    let trimmed_session =
        parse_opencode_session(&trimmed.bytes).expect("Failed to parse trimmed session");

    // Should return what's available, not error
    assert!(
        trimmed_session.messages.len() <= 10,
        "Should have at most 10 messages"
    );
}

// ============================================================================
// E2E Test: Inject Message Functionality
// ============================================================================

/// Validates inject_message correctly appends a user message.
#[test]
fn e2e_opencode_inject_user_message() {
    init_logging();
    tracing::info!("Test: e2e_opencode_inject_user_message");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let original_session =
        parse_opencode_session(&content.bytes).expect("Failed to parse original session");
    let original_len = original_session.messages.len();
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

    let new_session =
        parse_opencode_session(&content.bytes).expect("Failed to parse updated session");

    // Verify message count increased
    assert_eq!(
        new_session.messages.len(),
        original_len + 1,
        "Should have one more message"
    );

    // Verify injected message
    let injected = new_session.messages.last().unwrap();
    assert_eq!(
        injected.role, "user",
        "Injected message should have role 'user'"
    );
    assert_eq!(
        injected.content.as_ref().unwrap(),
        injected_text,
        "Injected content should match"
    );

    // Verify timestamp is present
    assert!(
        injected.timestamp.is_some(),
        "Injected message should have timestamp"
    );

    tracing::info!("Inject message validated");
}

/// Validates multiple message injections.
#[test]
fn e2e_opencode_inject_multiple_messages() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let mut content = writer
        .generate_session_file(&timeline, 1, &timeline.session)
        .expect("Failed to generate session");

    let messages = vec!["First follow-up", "Second follow-up", "Third follow-up"];

    for msg in &messages {
        writer.inject_message(&mut content, msg).expect("Failed to inject");
    }

    let result_session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Should have: 1 original + 3 injected = 4 messages
    assert_eq!(result_session.messages.len(), 4, "Should have 4 messages");

    // Verify injected messages are user messages
    for i in 1..4 {
        assert_eq!(
            result_session.messages[i].role, "user",
            "Injected message {} should be user",
            i
        );
    }
}

// ============================================================================
// E2E Test: Empty Session
// ============================================================================

/// Validates generating an empty session.
#[test]
fn e2e_opencode_empty_session() {
    init_logging();
    tracing::info!("Test: e2e_opencode_empty_session");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Messages array should be empty
    assert!(
        session.messages.is_empty(),
        "Empty session should have no messages"
    );

    // But session structure should still be valid
    assert!(
        !session.session_id.is_empty(),
        "session_id should still be present"
    );
    assert!(
        !session.created_at.is_empty(),
        "created_at should still be present"
    );
    assert!(
        !session.metadata.cwd.is_empty(),
        "metadata.cwd should still be present"
    );

    assert!(content.verify_checksum(), "Checksum should be valid");

    tracing::info!("Empty session validated");
}

// ============================================================================
// E2E Test: Out of Bounds Error
// ============================================================================

/// Validates that out-of-bounds event index returns an error.
#[test]
fn e2e_opencode_out_of_bounds_error() {
    init_logging();
    tracing::info!("Test: e2e_opencode_out_of_bounds_error");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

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
fn e2e_opencode_trim_nonexistent_file_error() {
    init_logging();

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let result =
        writer.trim_session_file(Path::new("/nonexistent/path/session.json"), 5, &timeline);

    assert!(result.is_err(), "Should error for nonexistent file");
}

// ============================================================================
// E2E Test: Round-Trip Validation
// ============================================================================

/// Validates that generated session can be written, read, and parsed identically.
#[test]
fn e2e_opencode_round_trip() {
    init_logging();
    tracing::info!("Test: e2e_opencode_round_trip");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    // Generate session
    let original = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    // Write to file
    let session_file = temp_dir.path().join("round_trip.json");
    std::fs::write(&session_file, &original.bytes).expect("Failed to write file");

    // Read back
    let read_bytes = std::fs::read(&session_file).expect("Failed to read file");

    // Parse both
    let orig_session = parse_opencode_session(&original.bytes).expect("Failed to parse original");
    let read_session = parse_opencode_session(&read_bytes).expect("Failed to parse read");

    // Compare key fields
    assert_eq!(
        orig_session.session_id, read_session.session_id,
        "session_id should match"
    );
    assert_eq!(orig_session.model, read_session.model, "model should match");
    assert_eq!(
        orig_session.messages.len(),
        read_session.messages.len(),
        "Message count should match"
    );

    for (i, (orig, read)) in
        orig_session.messages.iter().zip(read_session.messages.iter()).enumerate()
    {
        assert_eq!(orig.role, read.role, "Message {} role should match", i);
    }

    tracing::info!(
        "Round-trip validated for {} messages",
        orig_session.messages.len()
    );
}

// ============================================================================
// E2E Test: Error Tool Results
// ============================================================================

/// Validates that error tool results are correctly represented.
#[test]
fn e2e_opencode_error_tool_result() {
    init_logging();
    tracing::info!("Test: e2e_opencode_error_tool_result");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Find the error tool message (from "cat /nonexistent/file.txt")
    let error_tool = session
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .find(|m| m.content.as_ref().map(|c| c.contains("No such file")).unwrap_or(false));

    assert!(error_tool.is_some(), "Should have error tool message");
    let error_content = error_tool.unwrap().content.as_ref().unwrap();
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
fn e2e_opencode_session_writer_default() {
    let writer: OpenCodeSessionWriter = Default::default();
    assert_eq!(writer.agent_type(), AgentType::OpenCode);
    assert_eq!(writer.file_extension(), "json");
}

/// Validates Clone implementation.
#[test]
fn e2e_opencode_session_writer_clone() {
    let writer1 = OpenCodeSessionWriter::new();
    let writer2 = writer1.clone();

    assert_eq!(writer1.agent_type(), writer2.agent_type());
    assert_eq!(writer1.file_extension(), writer2.file_extension());
}

// ============================================================================
// E2E Test: JSON Pretty Printing
// ============================================================================

/// Validates that output is pretty-printed JSON.
#[test]
fn e2e_opencode_json_pretty_printed() {
    init_logging();
    tracing::info!("Test: e2e_opencode_json_pretty_printed");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let content_str = content.as_str().expect("Content should be valid UTF-8");

    // Pretty-printed JSON should have multiple lines
    let line_count = content_str.lines().count();
    assert!(
        line_count > 10,
        "Pretty-printed JSON should have many lines, got {}",
        line_count
    );

    // Should have indentation
    assert!(
        content_str.contains("  "),
        "Pretty-printed JSON should have indentation"
    );

    tracing::info!("JSON pretty printing validated: {} lines", line_count);
}

// ============================================================================
// E2E Test: Message Sequence Validation
// ============================================================================

/// Validates the correct sequence of messages: assistant, assistant(tool), tool, ...
#[test]
fn e2e_opencode_message_sequence() {
    init_logging();
    tracing::info!("Test: e2e_opencode_message_sequence");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let writer = OpenCodeSessionWriter::new();
    let timeline = create_comprehensive_opencode_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let session = parse_opencode_session(&content.bytes).expect("Failed to parse session");

    // Verify tool messages follow assistant messages with tool_calls
    for i in 0..session.messages.len() {
        let msg = &session.messages[i];

        if msg.role == "tool" {
            // Tool message should follow an assistant message with matching tool_call
            assert!(i > 0, "Tool message cannot be first");

            let prev = &session.messages[i - 1];
            assert_eq!(
                prev.role, "assistant",
                "Tool message at index {} should follow assistant, found {}",
                i, prev.role
            );

            // Previous assistant should have tool_calls
            assert!(
                prev.tool_calls.is_some(),
                "Previous assistant message should have tool_calls"
            );
        }
    }

    tracing::info!("Message sequence validated");
}
