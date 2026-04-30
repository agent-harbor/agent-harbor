// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose session writer implementation.
//!
//! This module provides [`GooseSessionWriter`] that generates session files
//! in the JSONL format used by Goose. The format features a header line with
//! session metadata followed by message entries with role-based content blocks.
//!
//! # Session File Structure
//!
//! Goose session files are stored at:
//! ```text
//! ~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
//! ```
//!
//! The first line is always the session header, followed by message entries.
//!
//! # Entry Types
//!
//! - **Header**: First line with session metadata (working_dir, model, provider, etc.)
//! - **Message**: User or assistant messages with content blocks
//! - **ToolRequest**: Part of assistant message content for tool invocations
//! - **ToolResponse**: Part of assistant message for tool results
//!
//! # References
//!
//! - Goose project: https://github.com/block/goose
//! - Session format based on reverse engineering of Goose session files

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// MIME type for JSONL files.
const JSONL_MIME_TYPE: &str = "application/x-jsonlines";

/// File extension for Goose session files.
const FILE_EXTENSION: &str = "jsonl";

/// Default provider for Goose sessions.
const DEFAULT_PROVIDER: &str = "anthropic";

// ============================================================================
// Data Structures for Goose Session Format
// ============================================================================

/// Goose session header (first line of the JSONL file).
///
/// Contains metadata about the session including working directory, model,
/// provider, and session statistics.
///
/// # Example JSON
///
/// ```json
/// {
///   "working_dir": "/home/user/project",
///   "description": "Session started at 2025-06-25",
///   "message_count": 12,
///   "total_tokens": 4523,
///   "model": "claude-3-5-sonnet-20241022",
///   "provider": "anthropic",
///   "session_id": "abc123-def456",
///   "created": 1719324750.123
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GooseHeader {
    /// Working directory at session start
    pub working_dir: String,
    /// Human-readable session description
    pub description: String,
    /// Number of messages in the session
    pub message_count: usize,
    /// Total tokens used in the session
    pub total_tokens: u64,
    /// Model identifier (e.g., "claude-3-5-sonnet-20241022")
    pub model: String,
    /// Provider identifier (e.g., "anthropic", "openai")
    pub provider: String,
    /// Unique session identifier
    pub session_id: String,
    /// Unix timestamp as float (seconds since epoch with fractional part)
    pub created: f64,
}

/// Goose message entry (lines 2+ in the JSONL file).
///
/// Represents a user or assistant message with typed content blocks.
///
/// # Example JSON
///
/// ```json
/// {
///   "role": "assistant",
///   "content": [
///     {"type": "text", "text": "I'll help you with that."},
///     {"type": "toolRequest", "id": "tc_001", "tool_name": "developer__shell", "arguments": {"command": "ls -la"}}
///   ],
///   "created": 1719324752.0
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GooseMessage {
    /// Message role: "user" or "assistant"
    pub role: String,
    /// Content blocks (text, toolRequest, toolResponse)
    pub content: Vec<GooseContentBlock>,
    /// Unix timestamp as float (seconds since epoch with fractional part)
    pub created: f64,
}

impl GooseMessage {
    /// Create a new user message with text content.
    ///
    /// # Arguments
    ///
    /// * `text` - The user's message text
    /// * `timestamp` - When the message was created
    pub fn user_text(text: String, timestamp: DateTime<Utc>) -> Self {
        Self {
            role: "user".to_string(),
            content: vec![GooseContentBlock::Text { text }],
            created: datetime_to_float(timestamp),
        }
    }

    /// Create a new assistant message with text content.
    ///
    /// # Arguments
    ///
    /// * `text` - The assistant's message text
    /// * `timestamp` - When the message was created
    pub fn assistant_text(text: String, timestamp: DateTime<Utc>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::Text { text }],
            created: datetime_to_float(timestamp),
        }
    }

    /// Create an assistant message with a tool request.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier for the tool request
    /// * `tool_name` - Name of the tool being requested
    /// * `arguments` - Tool arguments as JSON
    /// * `timestamp` - When the message was created
    pub fn tool_request(
        id: String,
        tool_name: String,
        arguments: serde_json::Value,
        timestamp: DateTime<Utc>,
    ) -> Self {
        Self {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::ToolRequest {
                id,
                tool_name,
                arguments,
            }],
            created: datetime_to_float(timestamp),
        }
    }

    /// Create an assistant message with a tool response.
    ///
    /// # Arguments
    ///
    /// * `id` - ID of the tool request this responds to
    /// * `tool_name` - Name of the tool that was executed
    /// * `content` - Tool execution result content
    /// * `timestamp` - When the response was created
    pub fn tool_response(
        id: String,
        tool_name: String,
        content: String,
        timestamp: DateTime<Utc>,
    ) -> Self {
        Self {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::ToolResponse {
                id,
                tool_name,
                content,
            }],
            created: datetime_to_float(timestamp),
        }
    }
}

/// Content block within a Goose message.
///
/// Goose uses camelCase for type tags (text, toolRequest, toolResponse).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum GooseContentBlock {
    /// Plain text content
    Text {
        /// The text content
        text: String,
    },
    /// Tool invocation request
    ToolRequest {
        /// Unique identifier for this tool request
        id: String,
        /// Name of the tool to execute (e.g., "developer__shell")
        tool_name: String,
        /// Tool arguments as JSON
        arguments: serde_json::Value,
    },
    /// Tool execution response
    ToolResponse {
        /// ID of the corresponding tool request
        id: String,
        /// Name of the tool that was executed
        tool_name: String,
        /// Tool execution result content
        content: String,
    },
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Convert a DateTime<Utc> to a Unix timestamp float.
///
/// Goose uses floating-point Unix timestamps for the `created` field.
fn datetime_to_float(dt: DateTime<Utc>) -> f64 {
    dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64 / 1_000_000_000.0)
}

/// Map Agent Harbor tool names to Goose tool names.
///
/// Goose uses a specific naming convention for tools, where developer tools
/// are prefixed with "developer__".
///
/// # Tool Name Mapping
///
/// | Agent Harbor Tool | Goose Tool                |
/// |-------------------|---------------------------|
/// | Bash              | developer__shell          |
/// | Read              | developer__text_editor    |
/// | Write             | developer__text_editor    |
/// | Edit              | developer__text_editor    |
/// | Grep              | developer__text_editor    |
/// | Glob              | developer__text_editor    |
fn map_tool_name_to_goose(tool_name: &str) -> String {
    match tool_name {
        "Bash" | "bash" => "developer__shell".to_string(),
        "Read" | "read" | "Write" | "write" | "Edit" | "edit" | "Grep" | "grep" | "Glob"
        | "glob" => "developer__text_editor".to_string(),
        other => format!("developer__{}", other.to_lowercase()),
    }
}

/// Generate a unique tool call ID in the Goose format.
///
/// Goose uses IDs in the format "tc_<alphanumeric>".
fn generate_tool_call_id() -> String {
    let uuid = Uuid::new_v4();
    let hex = uuid.as_simple().to_string();
    format!("tc_{}", &hex[..12])
}

/// Get the user's home directory.
///
/// Falls back to /tmp if home directory cannot be determined.
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

// ============================================================================
// Goose Session Writer Implementation
// ============================================================================

/// Goose session writer implementation.
///
/// This writer generates session files in the JSONL format used by Goose,
/// with a header line followed by message entries containing text and tool
/// request/response content blocks.
///
/// # Thread Safety
///
/// This type is `Send + Sync` and can be safely shared across threads.
///
/// # Example
///
/// ```rust
/// use ah_agents::goose::GooseSessionWriter;
/// use ah_core::AgentType;
///
/// let writer = GooseSessionWriter::new();
/// assert_eq!(writer.agent_type(), AgentType::Goose);
/// assert_eq!(writer.file_extension(), "jsonl");
/// ```
#[derive(Debug, Clone, Default)]
pub struct GooseSessionWriter {
    // No additional state needed for now, but could add options like
    // default model/provider configuration in the future.
}

impl GooseSessionWriter {
    /// Create a new Goose session writer.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_agents::goose::GooseSessionWriter;
    ///
    /// let writer = GooseSessionWriter::new();
    /// ```
    pub fn new() -> Self {
        Self {}
    }

    /// Serialize a line (header or message) to JSONL bytes.
    ///
    /// # Arguments
    ///
    /// * `value` - The value to serialize (must implement Serialize)
    ///
    /// # Returns
    ///
    /// JSON string with newline appended, or an error if serialization fails.
    fn serialize_line<T: Serialize>(value: &T) -> std::result::Result<String, serde_json::Error> {
        let mut json = serde_json::to_string(value)?;
        json.push('\n');
        Ok(json)
    }

    /// Parse a JSONL file into header and messages.
    ///
    /// # Arguments
    ///
    /// * `content` - The JSONL content as a byte slice
    ///
    /// # Returns
    ///
    /// A tuple of (header, messages) parsed from the content.
    fn parse_jsonl(
        &self,
        content: &[u8],
    ) -> std::result::Result<(Option<GooseHeader>, Vec<GooseMessage>), anyhow::Error> {
        let reader = BufReader::new(content);
        let mut header: Option<GooseHeader> = None;
        let mut messages: Vec<GooseMessage> = Vec::new();

        for (line_num, line_result) in reader.lines().enumerate() {
            let line = line_result?;
            if line.trim().is_empty() {
                continue;
            }

            if line_num == 0 {
                // First non-empty line is the header
                header = Some(serde_json::from_str(&line).map_err(|e| {
                    anyhow::anyhow!("Failed to parse header at line {}: {}", line_num + 1, e)
                })?);
            } else {
                // Subsequent lines are messages
                let message: GooseMessage = serde_json::from_str(&line).map_err(|e| {
                    anyhow::anyhow!("Failed to parse message at line {}: {}", line_num + 1, e)
                })?;
                messages.push(message);
            }
        }

        Ok((header, messages))
    }

    /// Create the session header from metadata.
    ///
    /// # Arguments
    ///
    /// * `session_metadata` - Session metadata to include in the header
    /// * `message_count` - Number of messages in the session
    ///
    /// # Returns
    ///
    /// A [`GooseHeader`] containing the session metadata.
    fn create_header(
        &self,
        session_metadata: &SessionMetadata,
        message_count: usize,
    ) -> GooseHeader {
        GooseHeader {
            working_dir: session_metadata.cwd.to_string_lossy().to_string(),
            description: format!(
                "Session started at {}",
                session_metadata.started_at.format("%Y-%m-%d")
            ),
            message_count,
            total_tokens: 0, // Token count not available from timeline
            model: session_metadata
                .model
                .clone()
                .unwrap_or_else(|| "claude-3-5-sonnet-20241022".to_string()),
            provider: session_metadata
                .provider
                .clone()
                .unwrap_or_else(|| DEFAULT_PROVIDER.to_string()),
            session_id: session_metadata.session_id.clone(),
            created: datetime_to_float(session_metadata.started_at),
        }
    }

    /// Convert observed events to Goose messages.
    ///
    /// This method handles the conversion of observed events to Goose message
    /// format:
    /// - `AgentMessage` (non-thinking) -> Assistant message with text content
    /// - `ToolExecution` -> Assistant message with toolRequest + toolResponse
    ///
    /// # Arguments
    ///
    /// * `timeline` - The event timeline to convert
    /// * `up_to_event_index` - Convert events up to (but not including) this index
    ///
    /// # Returns
    ///
    /// A vector of Goose messages.
    fn events_to_messages(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
    ) -> Vec<GooseMessage> {
        let mut messages: Vec<GooseMessage> = Vec::new();

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    // Skip thinking messages (Goose doesn't have a thinking block type)
                    if *is_thinking {
                        continue;
                    }

                    let message = GooseMessage::assistant_text(content.clone(), event.started_at);
                    messages.push(message);
                }

                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let tool_id = generate_tool_call_id();
                    let goose_tool_name = map_tool_name_to_goose(tool_name);

                    // Create tool request message
                    let request_message = GooseMessage::tool_request(
                        tool_id.clone(),
                        goose_tool_name.clone(),
                        args.clone(),
                        event.started_at,
                    );
                    messages.push(request_message);

                    // Create tool response message
                    // Use completed_at if available, otherwise add a small offset
                    let response_time = event
                        .completed_at
                        .unwrap_or_else(|| event.started_at + chrono::Duration::milliseconds(100));
                    let response_message = GooseMessage::tool_response(
                        tool_id,
                        goose_tool_name,
                        result.content.clone(),
                        response_time,
                    );
                    messages.push(response_message);
                }

                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::UserMessage { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {
                    // These event types don't directly map to Goose messages
                    // They are typically side effects of tool executions
                    // or session-level metadata handled elsewhere
                    continue;
                }
            }
        }

        // Synthesize error responses for dangling toolRequest messages.
        // A toolRequest is "dangling" if no toolResponse with the same id
        // appears in the messages list.
        let dangling = Self::find_dangling_tool_request_ids(&messages);
        for (id, tool_name) in dangling {
            let response = GooseMessage {
                role: "user".to_string(),
                content: vec![GooseContentBlock::ToolResponse {
                    id,
                    tool_name,
                    content: "Tool execution was interrupted".to_string(),
                }],
                created: datetime_to_float(Utc::now()),
            };
            messages.push(response);
        }

        messages
    }

    /// Find toolRequest ids that have no matching toolResponse.
    /// Returns (id, tool_name) pairs for each dangling request.
    fn find_dangling_tool_request_ids(messages: &[GooseMessage]) -> Vec<(String, String)> {
        let mut request_ids: Vec<(String, String)> = Vec::new();
        let mut response_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

        for msg in messages {
            for block in &msg.content {
                match block {
                    GooseContentBlock::ToolRequest { id, tool_name, .. } => {
                        request_ids.push((id.clone(), tool_name.clone()));
                    }
                    GooseContentBlock::ToolResponse { id, .. } => {
                        response_ids.insert(id.clone());
                    }
                    _ => {}
                }
            }
        }

        request_ids.into_iter().filter(|(id, _)| !response_ids.contains(id)).collect()
    }
}

impl AgentSessionWriter for GooseSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Goose
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        // Validate the event index
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {} is out of bounds (timeline has {} events)",
                up_to_event_index,
                timeline.len()
            )));
        }

        // Convert observed events to messages
        let messages = self.events_to_messages(timeline, up_to_event_index);

        // Create header with message count
        let header = self.create_header(session_metadata, messages.len());

        // Serialize to JSONL
        let mut bytes = Vec::new();

        // Write header
        let header_json = Self::serialize_line(&header)
            .map_err(|e| ah_core::Error::generic(format!("Failed to serialize header: {}", e)))?;
        bytes.extend_from_slice(header_json.as_bytes());

        // Write messages
        for message in &messages {
            let message_json = Self::serialize_line(message).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize message: {}", e))
            })?;
            bytes.extend_from_slice(message_json.as_bytes());
        }

        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSONL_MIME_TYPE,
        ))
    }

    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        timeline: &ObservedEventTimeline,
    ) -> AhResult<SessionFileContent> {
        // Read the original file
        let content = std::fs::read(original_path).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to read session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        // Parse the JSONL content
        let (header, messages) = self.parse_jsonl(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        // Validate that we have a header
        let mut header = header.ok_or_else(|| {
            ah_core::Error::generic(format!(
                "Session file '{}' is missing header",
                original_path.display()
            ))
        })?;

        // Calculate how many messages to keep
        // The event index maps roughly to message count, but we take the minimum
        // of the requested index, available messages, and timeline events
        let message_count = std::cmp::min(up_to_event_index, messages.len());
        let actual_count = std::cmp::min(message_count, timeline.len());

        // Update header with new message count
        header.message_count = actual_count;

        // Serialize back to JSONL
        let mut bytes = Vec::new();

        // Write updated header
        let header_json = Self::serialize_line(&header)
            .map_err(|e| ah_core::Error::generic(format!("Failed to serialize header: {}", e)))?;
        bytes.extend_from_slice(header_json.as_bytes());

        // Write trimmed messages
        for message in messages.iter().take(actual_count) {
            let message_json = Self::serialize_line(message).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize message: {}", e))
            })?;
            bytes.extend_from_slice(message_json.as_bytes());
        }

        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSONL_MIME_TYPE,
        ))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        // Create a user message
        let user_message = GooseMessage::user_text(message.to_string(), Utc::now());

        // Serialize the message
        let message_json = Self::serialize_line(&user_message).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize user message: {}", e))
        })?;

        // Append to the content
        session_content.bytes.extend_from_slice(message_json.as_bytes());

        // Update the checksum
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);

        // Note: In a complete implementation, we would also update the header's
        // message_count, but that would require re-serializing the entire file.
        // For now, we just append the message.

        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // Goose stores sessions at: ~/.local/share/goose/sessions/
        let home = dirs_home();
        home.join(".local").join("share").join("goose").join("sessions")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ObservedEventKind, ToolResult as AhToolResult};
    use std::path::PathBuf;

    // ========================================================================
    // Test Helpers
    // ========================================================================

    /// Helper to create a test timeline with sample events.
    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "test-session-001".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_git_branch("main")
        .with_model("claude-3-5-sonnet-20241022")
        .with_provider("anthropic");

        let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);

        // Add an agent message event
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll help you with that task.".to_string(),
                is_thinking: false,
            },
            0,
        ));

        // Add a Bash tool execution event
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({
                    "command": "ls -la"
                }),
                result: AhToolResult::success("file1.txt\nfile2.txt"),
                duration_ms: 15,
            },
            100,
        ));

        // Add a Read tool execution event
        timeline.push_event(ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({
                    "file_path": "/home/user/project/src/main.rs"
                }),
                result: AhToolResult::success("fn main() {\n    println!(\"Hello, world!\");\n}"),
                duration_ms: 10,
            },
            200,
        ));

        // Add another agent message
        timeline.push_event(ObservedEvent::new(
            "event-004".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I found the main function in your code.".to_string(),
                is_thinking: false,
            },
            300,
        ));

        timeline
    }

    // ========================================================================
    // Verification Tests (Required by M8 spec)
    // ========================================================================

    /// Test that header matches expected format.
    ///
    /// Verification requirement: test_goose_session_header_format
    #[test]
    fn test_goose_session_header_format() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Parse the first line (header)
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let first_line = content_str.lines().next().expect("Should have at least one line");
        let header: GooseHeader = serde_json::from_str(first_line).expect("Failed to parse header");

        // Verify header fields
        assert_eq!(header.working_dir, "/home/user/project");
        assert!(header.description.starts_with("Session started at"));
        assert_eq!(header.session_id, "test-session-001");
        assert_eq!(header.model, "claude-3-5-sonnet-20241022");
        assert_eq!(header.provider, "anthropic");
        assert!(header.created > 0.0);

        // Message count should match: 1 text + 2 tool (request+response each) + 1 text = 6
        assert_eq!(header.message_count, 6);
    }

    /// Test that toolRequest/toolResponse are correctly formatted.
    ///
    /// Verification requirement: test_goose_tool_request_response_format
    #[test]
    fn test_goose_tool_request_response_format() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Parse the JSONL content
        let (_, messages) = writer.parse_jsonl(&content.bytes).expect("Failed to parse");

        // Find the tool request message (should be index 1, after the first text message)
        let tool_request_msg = &messages[1];
        assert_eq!(tool_request_msg.role, "assistant");
        assert_eq!(tool_request_msg.content.len(), 1);

        match &tool_request_msg.content[0] {
            GooseContentBlock::ToolRequest {
                id,
                tool_name,
                arguments,
            } => {
                assert!(id.starts_with("tc_"), "Tool ID should start with 'tc_'");
                assert_eq!(
                    tool_name, "developer__shell",
                    "Bash should map to developer__shell"
                );
                assert!(arguments.get("command").is_some());
            }
            _ => panic!(
                "Expected ToolRequest, got {:?}",
                tool_request_msg.content[0]
            ),
        }

        // Find the tool response message (should be index 2)
        let tool_response_msg = &messages[2];
        assert_eq!(tool_response_msg.role, "assistant");
        assert_eq!(tool_response_msg.content.len(), 1);

        match &tool_response_msg.content[0] {
            GooseContentBlock::ToolResponse {
                id,
                tool_name,
                content,
            } => {
                assert!(id.starts_with("tc_"), "Tool ID should start with 'tc_'");
                assert_eq!(tool_name, "developer__shell");
                assert!(content.contains("file1.txt"));
            }
            _ => panic!(
                "Expected ToolResponse, got {:?}",
                tool_response_msg.content[0]
            ),
        }

        // Verify Read tool maps to developer__text_editor
        let read_request_msg = &messages[3];
        match &read_request_msg.content[0] {
            GooseContentBlock::ToolRequest { tool_name, .. } => {
                assert_eq!(
                    tool_name, "developer__text_editor",
                    "Read should map to developer__text_editor"
                );
            }
            _ => panic!("Expected ToolRequest for Read"),
        }
    }

    /// Test for full session generation.
    ///
    /// Verification requirement: test_goose_session_generation
    #[test]
    fn test_goose_session_generation() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session file with all events
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Verify MIME type
        assert_eq!(content.mime_type, "application/x-jsonlines");

        // Verify content is not empty
        assert!(!content.is_empty());

        // Verify checksum is valid
        assert!(content.verify_checksum());

        // Parse the content and verify structure
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();

        // Should have: 1 header + 1 text + 2 bash (req+resp) + 2 read (req+resp) + 1 text = 7 lines
        assert_eq!(
            lines.len(),
            7,
            "Should have 7 lines (1 header + 6 messages)"
        );

        // Verify each line is valid JSON
        for (i, line) in lines.iter().enumerate() {
            if i == 0 {
                let _: GooseHeader = serde_json::from_str(line)
                    .unwrap_or_else(|_| panic!("Line {} should be valid header JSON", i + 1));
            } else {
                let _: GooseMessage = serde_json::from_str(line)
                    .unwrap_or_else(|_| panic!("Line {} should be valid message JSON", i + 1));
            }
        }
    }

    /// Test for trimming sessions.
    ///
    /// Verification requirement: test_goose_session_trim
    #[test]
    fn test_goose_session_trim() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate full session first
        let full_content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate full session file");

        // Write to a temp file
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.jsonl");
        std::fs::write(&temp_file, &full_content.bytes).expect("Failed to write temp file");

        // Trim to first 3 messages
        let trimmed = writer
            .trim_session_file(&temp_file, 3, &timeline)
            .expect("Failed to trim session file");

        // Verify trimmed content
        let trimmed_str = trimmed.as_str().expect("Trimmed content should be valid UTF-8");
        let lines: Vec<&str> = trimmed_str.lines().collect();

        // Should have: 1 header + 3 messages = 4 lines
        assert_eq!(
            lines.len(),
            4,
            "Should have 4 lines (1 header + 3 messages)"
        );

        // Verify header message_count is updated
        let header: GooseHeader = serde_json::from_str(lines[0]).expect("Should parse header");
        assert_eq!(header.message_count, 3);

        // Verify checksum is valid
        assert!(trimmed.verify_checksum());
    }

    // ========================================================================
    // Additional Tests
    // ========================================================================

    /// Test generating partial session file.
    #[test]
    fn test_generate_partial_session() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session with only first event (agent message)
        let content = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session file");

        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();

        // Should have: 1 header + 1 message = 2 lines
        assert_eq!(lines.len(), 2, "Should have 2 lines");

        // Verify header message_count
        let header: GooseHeader = serde_json::from_str(lines[0]).expect("Should parse header");
        assert_eq!(header.message_count, 1);
    }

    /// Test generating empty session (just header).
    #[test]
    fn test_generate_empty_session() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session with no events
        let content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate empty session file");

        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();

        // Should have just the header
        assert_eq!(lines.len(), 1, "Should have 1 line (header only)");

        let header: GooseHeader = serde_json::from_str(lines[0]).expect("Should parse header");
        assert_eq!(header.message_count, 0);
    }

    /// Test error handling for out-of-bounds event index.
    #[test]
    fn test_generate_session_out_of_bounds() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        // Try to generate with index beyond timeline length
        let result = writer.generate_session_file(&timeline, 100, &timeline.session);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("out of bounds"));
    }

    /// Test message injection.
    #[test]
    fn test_inject_message() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let original_len = content.len();
        let original_checksum = content.checksum.clone();

        // Inject a user message
        writer
            .inject_message(&mut content, "Please continue with the analysis.")
            .expect("Failed to inject message");

        // Verify content grew
        assert!(content.len() > original_len);

        // Verify checksum changed
        assert_ne!(content.checksum, original_checksum);

        // Verify new checksum is valid
        assert!(content.verify_checksum());

        // Parse and verify the injected message
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(lines.len(), 8, "Should have 8 lines after injection");

        // Verify last message is the injected user message
        let last_message: GooseMessage =
            serde_json::from_str(lines[7]).expect("Failed to parse last message");
        assert_eq!(last_message.role, "user");
        match &last_message.content[0] {
            GooseContentBlock::Text { text } => {
                assert_eq!(text, "Please continue with the analysis.");
            }
            _ => panic!("Expected Text content block"),
        }
    }

    /// Test file extension.
    #[test]
    fn test_file_extension() {
        let writer = GooseSessionWriter::new();
        assert_eq!(writer.file_extension(), "jsonl");
    }

    /// Test storage pattern.
    #[test]
    fn test_storage_pattern() {
        let writer = GooseSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));

        // Should end with .local/share/goose/sessions
        // Use forward-slash normalization for cross-platform comparison
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        assert!(
            pattern_str.ends_with(".local/share/goose/sessions"),
            "Expected pattern ending with .local/share/goose/sessions, got: {}",
            pattern_str,
        );
    }

    /// Test agent type.
    #[test]
    fn test_agent_type() {
        let writer = GooseSessionWriter::new();
        assert_eq!(writer.agent_type(), AgentType::Goose);
    }

    /// Test Default implementation.
    #[test]
    fn test_default() {
        let writer: GooseSessionWriter = Default::default();
        assert_eq!(writer.agent_type(), AgentType::Goose);
    }

    /// Test Clone implementation.
    #[test]
    fn test_clone() {
        let writer1 = GooseSessionWriter::new();
        let writer2 = writer1.clone();
        assert_eq!(writer1.agent_type(), writer2.agent_type());
    }

    /// Test thinking messages are skipped.
    #[test]
    fn test_thinking_messages_skipped() {
        let writer = GooseSessionWriter::new();

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);

        // Add a thinking message (should be skipped)
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Let me think about this...".to_string(),
                is_thinking: true,
            },
            0,
        ));

        // Add a regular message (should be included)
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Here is my response.".to_string(),
                is_thinking: false,
            },
            100,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let (_, messages) = writer.parse_jsonl(&content.bytes).expect("Failed to parse");

        // Only one message (the non-thinking one)
        assert_eq!(messages.len(), 1);
        match &messages[0].content[0] {
            GooseContentBlock::Text { text } => {
                assert_eq!(text, "Here is my response.");
            }
            _ => panic!("Expected Text content block"),
        }
    }

    /// Test tool name mapping.
    #[test]
    fn test_tool_name_mapping() {
        assert_eq!(map_tool_name_to_goose("Bash"), "developer__shell");
        assert_eq!(map_tool_name_to_goose("bash"), "developer__shell");
        assert_eq!(map_tool_name_to_goose("Read"), "developer__text_editor");
        assert_eq!(map_tool_name_to_goose("Write"), "developer__text_editor");
        assert_eq!(map_tool_name_to_goose("Edit"), "developer__text_editor");
        assert_eq!(map_tool_name_to_goose("Grep"), "developer__text_editor");
        assert_eq!(map_tool_name_to_goose("Glob"), "developer__text_editor");
        assert_eq!(
            map_tool_name_to_goose("CustomTool"),
            "developer__customtool"
        );
    }

    /// Test generate_tool_call_id format.
    #[test]
    fn test_generate_tool_call_id_format() {
        let id1 = generate_tool_call_id();
        let id2 = generate_tool_call_id();

        assert!(id1.starts_with("tc_"), "Tool ID should start with 'tc_'");
        assert!(id1.len() > 3, "Tool ID should have content after prefix");
        assert_ne!(id1, id2, "Generated tool IDs should be unique");
    }

    /// Test error tool result.
    #[test]
    fn test_error_tool_result() {
        let writer = GooseSessionWriter::new();

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);

        // Add a tool execution with error result
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({"command": "cat /nonexistent/file.txt"}),
                result: AhToolResult::error("No such file or directory"),
                duration_ms: 5,
            },
            0,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let (_, messages) = writer.parse_jsonl(&content.bytes).expect("Failed to parse");

        // Should have request and response
        assert_eq!(messages.len(), 2);

        // Check response contains error message
        match &messages[1].content[0] {
            GooseContentBlock::ToolResponse { content, .. } => {
                assert!(content.contains("No such file or directory"));
            }
            _ => panic!("Expected ToolResponse"),
        }
    }

    /// Test trimming nonexistent file.
    #[test]
    fn test_trim_nonexistent_file() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        let result =
            writer.trim_session_file(Path::new("/nonexistent/path/session.jsonl"), 5, &timeline);

        assert!(result.is_err());
    }

    /// Test datetime_to_float conversion.
    #[test]
    fn test_datetime_to_float() {
        let dt = chrono::Utc::now();
        let float_ts = datetime_to_float(dt);

        // Should be a positive number
        assert!(float_ts > 0.0);

        // Should be in the reasonable range for Unix timestamps
        assert!(float_ts > 1_700_000_000.0); // After 2023
        assert!(float_ts < 2_000_000_000.0); // Before 2033
    }

    /// Test GooseMessage constructors.
    #[test]
    fn test_goose_message_constructors() {
        let timestamp = chrono::Utc::now();

        // Test user_text
        let user_msg = GooseMessage::user_text("Hello".to_string(), timestamp);
        assert_eq!(user_msg.role, "user");
        assert_eq!(user_msg.content.len(), 1);

        // Test assistant_text
        let assistant_msg = GooseMessage::assistant_text("Hi there".to_string(), timestamp);
        assert_eq!(assistant_msg.role, "assistant");

        // Test tool_request
        let request_msg = GooseMessage::tool_request(
            "tc_123".to_string(),
            "developer__shell".to_string(),
            serde_json::json!({"command": "ls"}),
            timestamp,
        );
        assert_eq!(request_msg.role, "assistant");
        match &request_msg.content[0] {
            GooseContentBlock::ToolRequest { id, tool_name, .. } => {
                assert_eq!(id, "tc_123");
                assert_eq!(tool_name, "developer__shell");
            }
            _ => panic!("Expected ToolRequest"),
        }

        // Test tool_response
        let response_msg = GooseMessage::tool_response(
            "tc_123".to_string(),
            "developer__shell".to_string(),
            "output".to_string(),
            timestamp,
        );
        assert_eq!(response_msg.role, "assistant");
        match &response_msg.content[0] {
            GooseContentBlock::ToolResponse { id, content, .. } => {
                assert_eq!(id, "tc_123");
                assert_eq!(content, "output");
            }
            _ => panic!("Expected ToolResponse"),
        }
    }

    /// Test GooseContentBlock serialization.
    #[test]
    fn test_goose_content_block_serialization() {
        // Test Text
        let text_block = GooseContentBlock::Text {
            text: "Hello".to_string(),
        };
        let json = serde_json::to_string(&text_block).expect("Failed to serialize");
        assert!(json.contains("\"type\":\"text\""));
        let deserialized: GooseContentBlock =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(text_block, deserialized);

        // Test ToolRequest
        let request_block = GooseContentBlock::ToolRequest {
            id: "tc_001".to_string(),
            tool_name: "developer__shell".to_string(),
            arguments: serde_json::json!({"command": "ls"}),
        };
        let json = serde_json::to_string(&request_block).expect("Failed to serialize");
        assert!(json.contains("\"type\":\"toolRequest\""));
        let deserialized: GooseContentBlock =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(request_block, deserialized);

        // Test ToolResponse
        let response_block = GooseContentBlock::ToolResponse {
            id: "tc_001".to_string(),
            tool_name: "developer__shell".to_string(),
            content: "output".to_string(),
        };
        let json = serde_json::to_string(&response_block).expect("Failed to serialize");
        assert!(json.contains("\"type\":\"toolResponse\""));
        let deserialized: GooseContentBlock =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(response_block, deserialized);
    }

    /// Test GooseHeader serialization.
    #[test]
    fn test_goose_header_serialization() {
        let header = GooseHeader {
            working_dir: "/workspace".to_string(),
            description: "Test session".to_string(),
            message_count: 5,
            total_tokens: 1000,
            model: "claude-3-5-sonnet".to_string(),
            provider: "anthropic".to_string(),
            session_id: "test-123".to_string(),
            created: 1719324750.123,
        };

        let json = serde_json::to_string(&header).expect("Failed to serialize");
        let deserialized: GooseHeader = serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(header, deserialized);
    }

    /// Test trimming with fewer entries than requested.
    #[test]
    fn test_trim_with_fewer_entries() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        // Create a file with header + 2 messages
        let partial = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session");

        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.jsonl");
        std::fs::write(&temp_file, &partial.bytes).expect("Failed to write temp file");

        // Request trimming to 10 events (more than available)
        let trimmed = writer
            .trim_session_file(&temp_file, 10, &timeline)
            .expect("Should handle fewer entries gracefully");

        let trimmed_str = trimmed.as_str().expect("Should be valid UTF-8");
        let lines: Vec<&str> = trimmed_str.lines().collect();
        // Should get header + 1 message = 2 lines (minimum of file entries, requested, and timeline)
        assert_eq!(lines.len(), 2);
    }

    /// Test that find_dangling_tool_request_ids detects unmatched toolRequest.
    #[test]
    fn test_find_dangling_tool_request_ids() {
        let messages = vec![GooseMessage {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::ToolRequest {
                id: "tc_dangling123".to_string(),
                tool_name: "developer__shell".to_string(),
                arguments: serde_json::json!({"command": "ls"}),
            }],
            created: 1700000000.0,
        }];

        let dangling = GooseSessionWriter::find_dangling_tool_request_ids(&messages);
        assert_eq!(dangling.len(), 1);
        assert_eq!(dangling[0].0, "tc_dangling123");
        assert_eq!(dangling[0].1, "developer__shell");
    }

    /// Test that matched toolRequest/toolResponse pairs are not dangling.
    #[test]
    fn test_find_dangling_tool_request_ids_matched() {
        let messages = vec![
            GooseMessage {
                role: "assistant".to_string(),
                content: vec![GooseContentBlock::ToolRequest {
                    id: "tc_matched456".to_string(),
                    tool_name: "developer__shell".to_string(),
                    arguments: serde_json::json!({"command": "ls"}),
                }],
                created: 1700000000.0,
            },
            GooseMessage {
                role: "assistant".to_string(),
                content: vec![GooseContentBlock::ToolResponse {
                    id: "tc_matched456".to_string(),
                    tool_name: "developer__shell".to_string(),
                    content: "file1.txt".to_string(),
                }],
                created: 1700000001.0,
            },
        ];

        let dangling = GooseSessionWriter::find_dangling_tool_request_ids(&messages);
        assert!(dangling.is_empty());
    }

    /// Test that dangling toolRequest gets a synthetic error response.
    #[test]
    fn test_dangling_tool_request_synthesizes_error_response() {
        let mut messages = vec![GooseMessage {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::ToolRequest {
                id: "tc_interrupted789".to_string(),
                tool_name: "developer__shell".to_string(),
                arguments: serde_json::json!({"command": "ls"}),
            }],
            created: 1700000000.0,
        }];

        // Simulate the synthesis logic
        let dangling = GooseSessionWriter::find_dangling_tool_request_ids(&messages);
        assert_eq!(dangling.len(), 1);

        for (id, tool_name) in &dangling {
            messages.push(GooseMessage {
                role: "user".to_string(),
                content: vec![GooseContentBlock::ToolResponse {
                    id: id.clone(),
                    tool_name: tool_name.clone(),
                    content: "Tool execution was interrupted".to_string(),
                }],
                created: 1700000001.0,
            });
        }

        // Verify the synthetic response
        assert_eq!(messages.len(), 2);
        let synthetic = &messages[1];
        assert_eq!(synthetic.role, "user");
        match &synthetic.content[0] {
            GooseContentBlock::ToolResponse { id, content, .. } => {
                assert_eq!(id, "tc_interrupted789");
                assert_eq!(content, "Tool execution was interrupted");
            }
            _ => panic!("Expected ToolResponse"),
        }

        // Verify no more dangling
        let dangling_after = GooseSessionWriter::find_dangling_tool_request_ids(&messages);
        assert!(dangling_after.is_empty());
    }
}
