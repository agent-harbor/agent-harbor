// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode session writer implementation.
//!
//! This module provides [`OpenCodeSessionWriter`] that generates session files
//! in the JSON format used by OpenCode. Unlike JSONL-based formats, OpenCode uses
//! a single JSON object containing the entire session with messages array.
//!
//! # Session File Structure
//!
//! OpenCode session files are stored at:
//! ```text
//! ~/.local/share/opencode/sessions/<session-id>.json
//! ```
//!
//! # Message Types
//!
//! - **User**: User messages with content and timestamp
//! - **Assistant**: Assistant messages with content and optional tool_calls
//! - **Tool**: Tool execution results with tool_call_id linking to the request
//!
//! # References
//!
//! - OpenCode project: https://github.com/opencode-ai/opencode
//! - Session format based on reverse engineering of OpenCode session files

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// MIME type for JSON files.
const JSON_MIME_TYPE: &str = "application/json";

/// File extension for OpenCode session files.
const FILE_EXTENSION: &str = "json";

/// Default provider for OpenCode sessions.
const DEFAULT_PROVIDER: &str = "openai";

/// Default agent identifier.
const DEFAULT_AGENT: &str = "default";

// ============================================================================
// Data Structures for OpenCode Session Format
// ============================================================================

/// OpenCode session structure (entire JSON file).
///
/// Contains the full session including metadata, messages, and session info.
///
/// # Example JSON
///
/// ```json
/// {
///   "session_id": "abc123-def456-ghi789",
///   "created_at": "2025-09-09T23:36:16.000Z",
///   "updated_at": "2025-09-10T00:15:32.000Z",
///   "model": "openai/gpt-4",
///   "messages": [...],
///   "metadata": {...}
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeSession {
    /// Unique session identifier
    pub session_id: String,
    /// Session creation timestamp (ISO 8601)
    pub created_at: String,
    /// Last update timestamp (ISO 8601)
    pub updated_at: String,
    /// Model identifier (e.g., "openai/gpt-4", "anthropic/claude-3-opus")
    pub model: String,
    /// Array of messages in the session
    pub messages: Vec<OpenCodeMessage>,
    /// Session metadata
    pub metadata: OpenCodeMetadata,
}

/// OpenCode message entry.
///
/// Represents a user, assistant, or tool message in the session.
///
/// # Message Roles
///
/// - `user`: User input messages
/// - `assistant`: Assistant responses (may include tool_calls)
/// - `tool`: Tool execution results (links to assistant's tool_call via tool_call_id)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMessage {
    /// Message role: "user", "assistant", or "tool"
    pub role: String,
    /// Message content (optional for tool messages that only have tool_call_id)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Timestamp of the message (ISO 8601)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Tool calls requested by the assistant (only for assistant messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<OpenCodeToolCall>>,
    /// ID of the tool call this message responds to (only for tool messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl OpenCodeMessage {
    /// Create a new user message.
    ///
    /// # Arguments
    ///
    /// * `content` - The user's message text
    /// * `timestamp` - When the message was created
    pub fn user(content: String, timestamp: DateTime<Utc>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(content),
            timestamp: Some(format_timestamp(timestamp)),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    /// Create a new assistant message with text content.
    ///
    /// # Arguments
    ///
    /// * `content` - The assistant's message text
    /// * `timestamp` - When the message was created
    pub fn assistant_text(content: String, timestamp: DateTime<Utc>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: Some(content),
            timestamp: Some(format_timestamp(timestamp)),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    /// Create an assistant message with tool calls.
    ///
    /// # Arguments
    ///
    /// * `content` - Optional assistant text before the tool call
    /// * `tool_calls` - Array of tool calls requested
    /// * `timestamp` - When the message was created
    pub fn assistant_with_tools(
        content: Option<String>,
        tool_calls: Vec<OpenCodeToolCall>,
        timestamp: DateTime<Utc>,
    ) -> Self {
        Self {
            role: "assistant".to_string(),
            content,
            timestamp: Some(format_timestamp(timestamp)),
            tool_calls: Some(tool_calls),
            tool_call_id: None,
        }
    }

    /// Create a tool result message.
    ///
    /// # Arguments
    ///
    /// * `tool_call_id` - ID of the tool call this responds to
    /// * `content` - Tool execution result
    pub fn tool_result(tool_call_id: String, content: String) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(content),
            timestamp: None,
            tool_calls: None,
            tool_call_id: Some(tool_call_id),
        }
    }
}

/// OpenCode tool call structure.
///
/// Represents a function call requested by the assistant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeToolCall {
    /// Unique identifier for this tool call
    pub id: String,
    /// Type of call (always "function" for tool calls)
    #[serde(rename = "type")]
    pub call_type: String,
    /// Function details
    pub function: OpenCodeFunction,
}

impl OpenCodeToolCall {
    /// Create a new tool call.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier for this call
    /// * `name` - Function/tool name
    /// * `arguments` - JSON-encoded arguments string
    pub fn new(id: String, name: String, arguments: String) -> Self {
        Self {
            id,
            call_type: "function".to_string(),
            function: OpenCodeFunction { name, arguments },
        }
    }
}

/// OpenCode function details within a tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeFunction {
    /// Function/tool name
    pub name: String,
    /// JSON-encoded arguments string
    pub arguments: String,
}

/// OpenCode session metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMetadata {
    /// Current working directory
    pub cwd: String,
    /// Agent identifier
    pub agent: String,
    /// Provider identifier
    pub provider: String,
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Format a DateTime<Utc> as an ISO 8601 timestamp string with millisecond precision.
fn format_timestamp(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Map Agent Harbor tool names to OpenCode tool names.
///
/// OpenCode uses simpler tool names without the "developer__" prefix.
///
/// # Tool Name Mapping
///
/// | Agent Harbor Tool | OpenCode Tool |
/// |-------------------|---------------|
/// | Bash              | shell         |
/// | Read              | read_file     |
/// | Write             | write_file    |
/// | Edit              | edit_file     |
/// | Grep              | search        |
/// | Glob              | find          |
fn map_tool_name_to_opencode(tool_name: &str) -> String {
    match tool_name {
        "Bash" | "bash" => "shell".to_string(),
        "Read" | "read" => "read_file".to_string(),
        "Write" | "write" => "write_file".to_string(),
        "Edit" | "edit" => "edit_file".to_string(),
        "Grep" | "grep" => "search".to_string(),
        "Glob" | "glob" => "find".to_string(),
        other => other.to_lowercase(),
    }
}

/// Generate a unique tool call ID in the OpenCode format.
///
/// OpenCode uses IDs in the format "call_<alphanumeric>".
fn generate_call_id() -> String {
    let uuid = Uuid::new_v4();
    let hex = uuid.as_simple().to_string();
    format!("call_{}", &hex[..24])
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
// OpenCode Session Writer Implementation
// ============================================================================

/// OpenCode session writer implementation.
///
/// This writer generates session files in the JSON format used by OpenCode,
/// with a single JSON object containing the session structure and messages array.
///
/// # Thread Safety
///
/// This type is `Send + Sync` and can be safely shared across threads.
///
/// # Example
///
/// ```rust
/// use ah_agents::opencode_session::OpenCodeSessionWriter;
/// use ah_core::AgentType;
///
/// let writer = OpenCodeSessionWriter::new();
/// assert_eq!(writer.agent_type(), AgentType::OpenCode);
/// assert_eq!(writer.file_extension(), "json");
/// ```
#[derive(Debug, Clone, Default)]
pub struct OpenCodeSessionWriter {
    // No additional state needed for now.
}

impl OpenCodeSessionWriter {
    /// Create a new OpenCode session writer.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_agents::opencode_session::OpenCodeSessionWriter;
    ///
    /// let writer = OpenCodeSessionWriter::new();
    /// ```
    pub fn new() -> Self {
        Self {}
    }

    /// Parse a JSON session file.
    ///
    /// # Arguments
    ///
    /// * `content` - The JSON content as a byte slice
    ///
    /// # Returns
    ///
    /// The parsed OpenCodeSession.
    fn parse_session(&self, content: &[u8]) -> std::result::Result<OpenCodeSession, anyhow::Error> {
        let session: OpenCodeSession = serde_json::from_slice(content)
            .map_err(|e| anyhow::anyhow!("Failed to parse session JSON: {}", e))?;
        Ok(session)
    }

    /// Create the session structure from metadata and messages.
    ///
    /// # Arguments
    ///
    /// * `session_metadata` - Session metadata
    /// * `messages` - Array of messages
    ///
    /// # Returns
    ///
    /// An [`OpenCodeSession`] containing the full session data.
    fn create_session(
        &self,
        session_metadata: &SessionMetadata,
        messages: Vec<OpenCodeMessage>,
    ) -> OpenCodeSession {
        // Determine provider from model string if possible
        let provider = session_metadata.provider.clone().unwrap_or_else(|| {
            if let Some(model) = &session_metadata.model {
                if model.contains("gpt") || model.contains("openai") {
                    "openai".to_string()
                } else if model.contains("claude") || model.contains("anthropic") {
                    "anthropic".to_string()
                } else {
                    DEFAULT_PROVIDER.to_string()
                }
            } else {
                DEFAULT_PROVIDER.to_string()
            }
        });

        OpenCodeSession {
            session_id: session_metadata.session_id.clone(),
            created_at: format_timestamp(session_metadata.started_at),
            updated_at: format_timestamp(Utc::now()),
            model: session_metadata.model.clone().unwrap_or_else(|| "openai/gpt-4".to_string()),
            messages,
            metadata: OpenCodeMetadata {
                cwd: session_metadata.cwd.to_string_lossy().to_string(),
                agent: DEFAULT_AGENT.to_string(),
                provider,
            },
        }
    }

    /// Convert observed events to OpenCode messages.
    ///
    /// This method handles the conversion of observed events to OpenCode message
    /// format:
    /// - `AgentMessage` (non-thinking) -> Assistant message with content
    /// - `ToolExecution` -> Assistant message with tool_calls + Tool message with result
    ///
    /// # Arguments
    ///
    /// * `timeline` - The event timeline to convert
    /// * `up_to_event_index` - Convert events up to (but not including) this index
    ///
    /// # Returns
    ///
    /// A vector of OpenCode messages.
    fn events_to_messages(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
    ) -> Vec<OpenCodeMessage> {
        let mut messages: Vec<OpenCodeMessage> = Vec::new();

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    // Skip thinking messages (OpenCode doesn't have a thinking message type)
                    if *is_thinking {
                        continue;
                    }

                    let message =
                        OpenCodeMessage::assistant_text(content.clone(), event.started_at);
                    messages.push(message);
                }

                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let call_id = generate_call_id();
                    let opencode_tool_name = map_tool_name_to_opencode(tool_name);

                    // Serialize arguments to JSON string
                    let arguments =
                        serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());

                    // Create tool call
                    let tool_call =
                        OpenCodeToolCall::new(call_id.clone(), opencode_tool_name, arguments);

                    // Create assistant message with tool call
                    let assistant_message = OpenCodeMessage::assistant_with_tools(
                        None, // No text content before tool call
                        vec![tool_call],
                        event.started_at,
                    );
                    messages.push(assistant_message);

                    // Create tool result message
                    let tool_message =
                        OpenCodeMessage::tool_result(call_id, result.content.clone());
                    messages.push(tool_message);
                }

                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::UserMessage { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {
                    // These event types don't directly map to OpenCode messages
                    continue;
                }
            }
        }

        // Synthesize error results for dangling tool calls.
        // A tool call is "dangling" if an assistant message has a tool_calls
        // entry whose call_id has no matching tool result message.
        let dangling_call_ids = Self::find_dangling_tool_call_ids(&messages);
        for call_id in dangling_call_ids {
            let tool_message =
                OpenCodeMessage::tool_result(call_id, "Tool execution was interrupted".to_string());
            messages.push(tool_message);
        }

        messages
    }

    /// Find tool call IDs that have no matching tool result message.
    fn find_dangling_tool_call_ids(messages: &[OpenCodeMessage]) -> Vec<String> {
        let mut call_ids: Vec<String> = Vec::new();
        let mut result_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

        for msg in messages {
            if let Some(tool_calls) = &msg.tool_calls {
                for tc in tool_calls {
                    call_ids.push(tc.id.clone());
                }
            }
            if let Some(ref tcid) = msg.tool_call_id {
                result_ids.insert(tcid.clone());
            }
        }

        call_ids.into_iter().filter(|id| !result_ids.contains(id)).collect()
    }
}

impl AgentSessionWriter for OpenCodeSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::OpenCode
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

        // Create session structure
        let session = self.create_session(session_metadata, messages);

        // Serialize to JSON with pretty printing for readability
        let bytes = serde_json::to_vec_pretty(&session)
            .map_err(|e| ah_core::Error::generic(format!("Failed to serialize session: {}", e)))?;

        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSON_MIME_TYPE,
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

        // Parse the JSON content
        let mut session = self.parse_session(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        // Calculate how many messages to keep
        let message_count = std::cmp::min(up_to_event_index, session.messages.len());
        let actual_count = std::cmp::min(message_count, timeline.len());

        // Trim messages
        session.messages.truncate(actual_count);

        // Update the updated_at timestamp
        session.updated_at = format_timestamp(Utc::now());

        // Serialize back to JSON
        let bytes = serde_json::to_vec_pretty(&session).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize trimmed session: {}", e))
        })?;

        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSON_MIME_TYPE,
        ))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        // Parse the existing session
        let mut session = self.parse_session(&session_content.bytes).map_err(|e| {
            ah_core::Error::generic(format!("Failed to parse session content: {}", e))
        })?;

        // Add user message
        let user_message = OpenCodeMessage::user(message.to_string(), Utc::now());
        session.messages.push(user_message);

        // Update the updated_at timestamp
        session.updated_at = format_timestamp(Utc::now());

        // Serialize back to JSON
        let bytes = serde_json::to_vec_pretty(&session)
            .map_err(|e| ah_core::Error::generic(format!("Failed to serialize session: {}", e)))?;

        // Update the content
        session_content.bytes = bytes;
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);

        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // OpenCode stores sessions at: ~/.local/share/opencode/sessions/
        let home = dirs_home();
        home.join(".local").join("share").join("opencode").join("sessions")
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
        .with_model("openai/gpt-4")
        .with_provider("openai");

        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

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

    /// Test that JSON structure is correct.
    ///
    /// Verification requirement: test_opencode_session_format
    #[test]
    fn test_opencode_session_format() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Parse the JSON
        let session: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Failed to parse session JSON");

        // Verify session structure
        assert_eq!(session.session_id, "test-session-001");
        assert!(!session.created_at.is_empty());
        assert!(!session.updated_at.is_empty());
        assert_eq!(session.model, "openai/gpt-4");

        // Verify metadata
        assert_eq!(session.metadata.cwd, "/home/user/project");
        assert_eq!(session.metadata.agent, "default");
        assert_eq!(session.metadata.provider, "openai");

        // Verify we have messages
        // 1 text + 2 bash (call+result) + 2 read (call+result) + 1 text = 6
        assert_eq!(session.messages.len(), 6);

        // Verify timestamp format (ISO 8601)
        assert!(session.created_at.contains("T"));
        assert!(session.created_at.ends_with("Z"));
    }

    /// Test that tool_calls array is correct.
    ///
    /// Verification requirement: test_opencode_tool_calls_format
    #[test]
    fn test_opencode_tool_calls_format() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let session: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Failed to parse");

        // Find the assistant message with tool calls (should be index 1)
        let tool_call_msg = &session.messages[1];
        assert_eq!(tool_call_msg.role, "assistant");
        assert!(tool_call_msg.tool_calls.is_some());

        let tool_calls = tool_call_msg.tool_calls.as_ref().unwrap();
        assert_eq!(tool_calls.len(), 1);

        let tool_call = &tool_calls[0];
        assert!(
            tool_call.id.starts_with("call_"),
            "ID should start with 'call_'"
        );
        assert_eq!(tool_call.call_type, "function");
        assert_eq!(tool_call.function.name, "shell", "Bash should map to shell");
        assert!(tool_call.function.arguments.contains("command"));

        // Find the tool result message (should be index 2)
        let tool_result_msg = &session.messages[2];
        assert_eq!(tool_result_msg.role, "tool");
        assert!(tool_result_msg.tool_call_id.is_some());
        assert_eq!(
            tool_result_msg.tool_call_id.as_ref().unwrap(),
            &tool_call.id
        );
        assert!(tool_result_msg.content.as_ref().unwrap().contains("file1.txt"));

        // Verify Read tool maps to read_file
        let read_call_msg = &session.messages[3];
        let read_calls = read_call_msg.tool_calls.as_ref().unwrap();
        assert_eq!(
            read_calls[0].function.name, "read_file",
            "Read should map to read_file"
        );
    }

    /// Test for full session generation.
    ///
    /// Verification requirement: test_opencode_session_generation
    #[test]
    fn test_opencode_session_generation() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session file with all events
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Verify MIME type
        assert_eq!(content.mime_type, "application/json");

        // Verify content is not empty
        assert!(!content.is_empty());

        // Verify checksum is valid
        assert!(content.verify_checksum());

        // Verify it's valid JSON
        let _: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Should be valid JSON");
    }

    /// Test for trimming sessions.
    ///
    /// Verification requirement: test_opencode_session_trim
    #[test]
    fn test_opencode_session_trim() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate full session first
        let full_content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate full session file");

        // Write to a temp file
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.json");
        std::fs::write(&temp_file, &full_content.bytes).expect("Failed to write temp file");

        // Trim to first 3 messages
        let trimmed = writer
            .trim_session_file(&temp_file, 3, &timeline)
            .expect("Failed to trim session file");

        // Verify trimmed content
        let session: OpenCodeSession =
            serde_json::from_slice(&trimmed.bytes).expect("Failed to parse trimmed session");

        assert_eq!(session.messages.len(), 3);

        // Verify checksum is valid
        assert!(trimmed.verify_checksum());
    }

    // ========================================================================
    // Additional Tests
    // ========================================================================

    /// Test generating partial session file.
    #[test]
    fn test_generate_partial_session() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session with only first event (agent message)
        let content = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session file");

        let session: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Failed to parse");

        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].role, "assistant");
    }

    /// Test generating empty session.
    #[test]
    fn test_generate_empty_session() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session with no events
        let content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate empty session file");

        let session: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Failed to parse");

        assert!(session.messages.is_empty());
    }

    /// Test error handling for out-of-bounds event index.
    #[test]
    fn test_generate_session_out_of_bounds() {
        let writer = OpenCodeSessionWriter::new();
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
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let original_checksum = content.checksum.clone();

        // Inject a user message
        writer
            .inject_message(&mut content, "Please continue with the analysis.")
            .expect("Failed to inject message");

        // Verify checksum changed
        assert_ne!(content.checksum, original_checksum);

        // Verify new checksum is valid
        assert!(content.verify_checksum());

        // Parse and verify the injected message
        let session: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Failed to parse");

        assert_eq!(session.messages.len(), 7); // Original 6 + 1 injected

        let last_message = &session.messages[6];
        assert_eq!(last_message.role, "user");
        assert_eq!(
            last_message.content.as_ref().unwrap(),
            "Please continue with the analysis."
        );
    }

    /// Test file extension.
    #[test]
    fn test_file_extension() {
        let writer = OpenCodeSessionWriter::new();
        assert_eq!(writer.file_extension(), "json");
    }

    /// Test storage pattern.
    #[test]
    fn test_storage_pattern() {
        let writer = OpenCodeSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));

        // Should end with .local/share/opencode/sessions
        // Use forward-slash normalization for cross-platform comparison
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        assert!(
            pattern_str.ends_with(".local/share/opencode/sessions"),
            "Expected pattern ending with .local/share/opencode/sessions, got: {}",
            pattern_str,
        );
    }

    /// Test agent type.
    #[test]
    fn test_agent_type() {
        let writer = OpenCodeSessionWriter::new();
        assert_eq!(writer.agent_type(), AgentType::OpenCode);
    }

    /// Test Default implementation.
    #[test]
    fn test_default() {
        let writer: OpenCodeSessionWriter = Default::default();
        assert_eq!(writer.agent_type(), AgentType::OpenCode);
    }

    /// Test Clone implementation.
    #[test]
    fn test_clone() {
        let writer1 = OpenCodeSessionWriter::new();
        let writer2 = writer1.clone();
        assert_eq!(writer1.agent_type(), writer2.agent_type());
    }

    /// Test thinking messages are skipped.
    #[test]
    fn test_thinking_messages_skipped() {
        let writer = OpenCodeSessionWriter::new();

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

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

        let session: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Failed to parse");

        // Only one message (the non-thinking one)
        assert_eq!(session.messages.len(), 1);
        assert_eq!(
            session.messages[0].content.as_ref().unwrap(),
            "Here is my response."
        );
    }

    /// Test tool name mapping.
    #[test]
    fn test_tool_name_mapping() {
        assert_eq!(map_tool_name_to_opencode("Bash"), "shell");
        assert_eq!(map_tool_name_to_opencode("bash"), "shell");
        assert_eq!(map_tool_name_to_opencode("Read"), "read_file");
        assert_eq!(map_tool_name_to_opencode("Write"), "write_file");
        assert_eq!(map_tool_name_to_opencode("Edit"), "edit_file");
        assert_eq!(map_tool_name_to_opencode("Grep"), "search");
        assert_eq!(map_tool_name_to_opencode("Glob"), "find");
        assert_eq!(map_tool_name_to_opencode("CustomTool"), "customtool");
    }

    /// Test generate_call_id format.
    #[test]
    fn test_generate_call_id_format() {
        let id1 = generate_call_id();
        let id2 = generate_call_id();

        assert!(
            id1.starts_with("call_"),
            "Call ID should start with 'call_'"
        );
        assert!(id1.len() > 5, "Call ID should have content after prefix");
        assert_ne!(id1, id2, "Generated call IDs should be unique");
    }

    /// Test error tool result.
    #[test]
    fn test_error_tool_result() {
        let writer = OpenCodeSessionWriter::new();

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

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

        let session: OpenCodeSession =
            serde_json::from_slice(&content.bytes).expect("Failed to parse");

        // Should have assistant with tool call and tool result
        assert_eq!(session.messages.len(), 2);

        // Check tool result contains error
        assert_eq!(session.messages[1].role, "tool");
        assert!(
            session.messages[1]
                .content
                .as_ref()
                .unwrap()
                .contains("No such file or directory")
        );
    }

    /// Test trimming nonexistent file.
    #[test]
    fn test_trim_nonexistent_file() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        let result =
            writer.trim_session_file(Path::new("/nonexistent/path/session.json"), 5, &timeline);

        assert!(result.is_err());
    }

    /// Test OpenCodeMessage constructors.
    #[test]
    fn test_opencode_message_constructors() {
        let timestamp = chrono::Utc::now();

        // Test user
        let user_msg = OpenCodeMessage::user("Hello".to_string(), timestamp);
        assert_eq!(user_msg.role, "user");
        assert_eq!(user_msg.content, Some("Hello".to_string()));
        assert!(user_msg.timestamp.is_some());
        assert!(user_msg.tool_calls.is_none());
        assert!(user_msg.tool_call_id.is_none());

        // Test assistant_text
        let assistant_msg = OpenCodeMessage::assistant_text("Hi there".to_string(), timestamp);
        assert_eq!(assistant_msg.role, "assistant");
        assert!(assistant_msg.tool_calls.is_none());

        // Test assistant_with_tools
        let tool_call = OpenCodeToolCall::new(
            "call_123".to_string(),
            "shell".to_string(),
            r#"{"command":"ls"}"#.to_string(),
        );
        let tools_msg = OpenCodeMessage::assistant_with_tools(None, vec![tool_call], timestamp);
        assert_eq!(tools_msg.role, "assistant");
        assert!(tools_msg.tool_calls.is_some());
        assert_eq!(tools_msg.tool_calls.as_ref().unwrap().len(), 1);

        // Test tool_result
        let tool_result_msg =
            OpenCodeMessage::tool_result("call_123".to_string(), "output".to_string());
        assert_eq!(tool_result_msg.role, "tool");
        assert_eq!(tool_result_msg.tool_call_id, Some("call_123".to_string()));
        assert_eq!(tool_result_msg.content, Some("output".to_string()));
    }

    /// Test OpenCodeToolCall constructor.
    #[test]
    fn test_opencode_tool_call_constructor() {
        let tool_call = OpenCodeToolCall::new(
            "call_abc".to_string(),
            "shell".to_string(),
            r#"{"command":"ls -la"}"#.to_string(),
        );

        assert_eq!(tool_call.id, "call_abc");
        assert_eq!(tool_call.call_type, "function");
        assert_eq!(tool_call.function.name, "shell");
        assert!(tool_call.function.arguments.contains("command"));
    }

    /// Test OpenCodeSession serialization roundtrip.
    #[test]
    fn test_opencode_session_serialization() {
        let session = OpenCodeSession {
            session_id: "test-123".to_string(),
            created_at: "2025-01-01T12:00:00.000Z".to_string(),
            updated_at: "2025-01-01T12:30:00.000Z".to_string(),
            model: "openai/gpt-4".to_string(),
            messages: vec![
                OpenCodeMessage::user("Hello".to_string(), Utc::now()),
                OpenCodeMessage::assistant_text("Hi".to_string(), Utc::now()),
            ],
            metadata: OpenCodeMetadata {
                cwd: "/workspace".to_string(),
                agent: "default".to_string(),
                provider: "openai".to_string(),
            },
        };

        let json = serde_json::to_string(&session).expect("Failed to serialize");
        let deserialized: OpenCodeSession =
            serde_json::from_str(&json).expect("Failed to deserialize");

        assert_eq!(session.session_id, deserialized.session_id);
        assert_eq!(session.model, deserialized.model);
        assert_eq!(session.messages.len(), deserialized.messages.len());
    }

    /// Test provider inference from model name.
    #[test]
    fn test_provider_inference() {
        let writer = OpenCodeSessionWriter::new();

        // Test OpenAI model
        let metadata = SessionMetadata::new("test".to_string(), PathBuf::from("/workspace"))
            .with_model("gpt-4-turbo");
        let _timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata.clone());
        let session = writer.create_session(&metadata, vec![]);
        assert_eq!(session.metadata.provider, "openai");

        // Test Anthropic model
        let metadata = SessionMetadata::new("test".to_string(), PathBuf::from("/workspace"))
            .with_model("claude-3-opus");
        let session = writer.create_session(&metadata, vec![]);
        assert_eq!(session.metadata.provider, "anthropic");

        // Test explicit provider overrides inference
        let metadata = SessionMetadata::new("test".to_string(), PathBuf::from("/workspace"))
            .with_model("gpt-4")
            .with_provider("custom-provider");
        let session = writer.create_session(&metadata, vec![]);
        assert_eq!(session.metadata.provider, "custom-provider");
    }

    /// Test trimming with fewer entries than requested.
    #[test]
    fn test_trim_with_fewer_entries() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        // Create a file with only 1 message
        let partial = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session");

        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.json");
        std::fs::write(&temp_file, &partial.bytes).expect("Failed to write temp file");

        // Request trimming to 10 events (more than available)
        let trimmed = writer
            .trim_session_file(&temp_file, 10, &timeline)
            .expect("Should handle fewer entries gracefully");

        let session: OpenCodeSession =
            serde_json::from_slice(&trimmed.bytes).expect("Failed to parse");

        // Should have 1 message (minimum of file messages, requested, and timeline)
        assert_eq!(session.messages.len(), 1);
    }

    /// Test format_timestamp produces valid ISO 8601.
    #[test]
    fn test_format_timestamp() {
        let now = Utc::now();
        let formatted = format_timestamp(now);

        // Should match pattern: YYYY-MM-DDTHH:MM:SS.mmmZ
        assert!(formatted.len() > 20);
        assert!(formatted.contains("T"));
        assert!(formatted.ends_with("Z"));

        // Should be parseable back
        let parsed = chrono::DateTime::parse_from_rfc3339(&formatted);
        assert!(
            parsed.is_ok(),
            "Timestamp should be valid RFC 3339: {}",
            formatted
        );
    }

    /// Test that find_dangling_tool_call_ids detects unmatched tool calls.
    #[test]
    fn test_find_dangling_tool_call_ids() {
        let messages = vec![OpenCodeMessage::assistant_with_tools(
            None,
            vec![OpenCodeToolCall::new(
                "call_dangling123".to_string(),
                "shell".to_string(),
                r#"{"command":"ls"}"#.to_string(),
            )],
            Utc::now(),
        )];

        let dangling = OpenCodeSessionWriter::find_dangling_tool_call_ids(&messages);
        assert_eq!(dangling.len(), 1);
        assert_eq!(dangling[0], "call_dangling123");
    }

    /// Test that matched tool_call/tool_result pairs are not dangling.
    #[test]
    fn test_find_dangling_tool_call_ids_matched() {
        let messages = vec![
            OpenCodeMessage::assistant_with_tools(
                None,
                vec![OpenCodeToolCall::new(
                    "call_matched456".to_string(),
                    "shell".to_string(),
                    r#"{"command":"ls"}"#.to_string(),
                )],
                Utc::now(),
            ),
            OpenCodeMessage::tool_result("call_matched456".to_string(), "output".to_string()),
        ];

        let dangling = OpenCodeSessionWriter::find_dangling_tool_call_ids(&messages);
        assert!(dangling.is_empty());
    }

    /// Test that dangling tool call gets a synthetic error result.
    #[test]
    fn test_dangling_tool_call_synthesizes_error_result() {
        let mut messages = vec![OpenCodeMessage::assistant_with_tools(
            None,
            vec![OpenCodeToolCall::new(
                "call_interrupted789".to_string(),
                "shell".to_string(),
                r#"{"command":"ls"}"#.to_string(),
            )],
            Utc::now(),
        )];

        // Simulate the synthesis logic
        let dangling = OpenCodeSessionWriter::find_dangling_tool_call_ids(&messages);
        assert_eq!(dangling.len(), 1);

        for call_id in &dangling {
            messages.push(OpenCodeMessage::tool_result(
                call_id.clone(),
                "Tool execution was interrupted".to_string(),
            ));
        }

        // Verify the synthetic result
        assert_eq!(messages.len(), 2);
        let synthetic = &messages[1];
        assert_eq!(synthetic.role, "tool");
        assert_eq!(
            synthetic.tool_call_id.as_ref().unwrap(),
            "call_interrupted789"
        );
        assert_eq!(
            synthetic.content.as_ref().unwrap(),
            "Tool execution was interrupted"
        );

        // Verify no more dangling
        let dangling_after = OpenCodeSessionWriter::find_dangling_tool_call_ids(&messages);
        assert!(dangling_after.is_empty());
    }
}
