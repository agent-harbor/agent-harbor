// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock agent session writer implementation.
//!
//! This module provides a [`MockAgentSessionWriter`] that generates session files
//! in JSONL format for the mock agent. Each line in the session file is a JSON
//! object representing an event.
//!
//! # Session File Format
//!
//! The mock agent uses a simple JSONL format where each line represents one event:
//!
//! - User messages: `{"type": "user_message", "content": "...", "timestamp": "..."}`
//! - Tool executions: `{"type": "tool_execution", "tool_name": "...", "args": {...}, "result": {...}, "timestamp": "..."}`
//! - Agent messages: `{"type": "agent_message", "content": "...", "is_thinking": false, "timestamp": "..."}`
//!
//! # Storage Pattern
//!
//! Session files are stored at: `~/.mock-agent/sessions/<session-id>.jsonl`
//!
//! # Example
//!
//! ```rust,ignore
//! use mock_agent::MockAgentSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = MockAgentSessionWriter::new();
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of JSONL", content.len());
//! ```

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    Result as AhResult, SessionFileContent, SessionMetadata, ToolResult,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// MIME type for JSONL files.
const JSONL_MIME_TYPE: &str = "application/x-jsonlines";

/// File extension for mock agent session files.
const FILE_EXTENSION: &str = "jsonl";

/// Session file entry representing a single event in the mock agent format.
///
/// This enum models all the event types that can appear in a mock agent session file.
/// Each variant corresponds to a different type of interaction during the agent session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEntry {
    /// A user message input to the agent.
    UserMessage {
        /// The text content of the user's message
        content: String,
        /// ISO 8601 timestamp of when the message was sent
        timestamp: String,
    },

    /// A tool execution performed by the agent.
    ToolExecution {
        /// Name of the tool that was executed
        tool_name: String,
        /// Arguments passed to the tool
        args: serde_json::Value,
        /// Result of the tool execution
        result: SessionToolResult,
        /// ISO 8601 timestamp of when the tool was executed
        timestamp: String,
    },

    /// An agent message (response from the agent).
    AgentMessage {
        /// The text content of the agent's message
        content: String,
        /// Whether this is thinking/reasoning content vs. user-facing output
        is_thinking: bool,
        /// ISO 8601 timestamp of when the message was generated
        timestamp: String,
    },

    /// File modification event.
    FileModification {
        /// Path to the modified file
        path: String,
        /// Type of modification (created, modified, deleted, renamed)
        modification_type: String,
        /// Number of bytes changed
        bytes_changed: u64,
        /// ISO 8601 timestamp of when the modification occurred
        timestamp: String,
    },

    /// Terminal command execution.
    TerminalCommand {
        /// The command that was executed
        command: String,
        /// Command arguments
        args: Vec<String>,
        /// Exit code (null if killed by signal)
        exit_code: Option<i32>,
        /// ISO 8601 timestamp of when the command was executed
        timestamp: String,
    },
}

/// Tool execution result in session file format.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionToolResult {
    /// The content returned by the tool
    pub content: String,
    /// Whether the execution resulted in an error
    pub is_error: bool,
}

impl From<&ToolResult> for SessionToolResult {
    fn from(result: &ToolResult) -> Self {
        Self {
            content: result.content.clone(),
            is_error: result.is_error,
        }
    }
}

impl SessionEntry {
    /// Create a session entry from an observed event.
    ///
    /// Converts an [`ObservedEvent`] to the mock agent session file format.
    ///
    /// # Arguments
    ///
    /// * `event` - The observed event to convert
    ///
    /// # Returns
    ///
    /// A [`SessionEntry`] representing the event in session file format.
    pub fn from_observed_event(event: &ObservedEvent) -> Self {
        let timestamp = format_timestamp(event.started_at);

        match &event.kind {
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result,
                ..
            } => SessionEntry::ToolExecution {
                tool_name: tool_name.clone(),
                args: args.clone(),
                result: SessionToolResult::from(result),
                timestamp,
            },

            ObservedEventKind::FileModification {
                path,
                modification_type,
                bytes_changed,
            } => {
                let mod_type_str = match modification_type {
                    ah_core::FileModificationType::Created => "created",
                    ah_core::FileModificationType::Modified => "modified",
                    ah_core::FileModificationType::Deleted => "deleted",
                    ah_core::FileModificationType::Renamed { .. } => "renamed",
                };
                SessionEntry::FileModification {
                    path: path.to_string_lossy().to_string(),
                    modification_type: mod_type_str.to_string(),
                    bytes_changed: *bytes_changed,
                    timestamp,
                }
            }

            ObservedEventKind::TerminalCommand {
                command,
                args,
                exit_code,
                ..
            } => SessionEntry::TerminalCommand {
                command: command.clone(),
                args: args.clone(),
                exit_code: *exit_code,
                timestamp,
            },

            ObservedEventKind::AgentMessage {
                content,
                is_thinking,
            } => SessionEntry::AgentMessage {
                content: content.clone(),
                is_thinking: *is_thinking,
                timestamp,
            },

            ObservedEventKind::UserMessage { content } => SessionEntry::UserMessage {
                content: content.clone(),
                timestamp,
            },

            ObservedEventKind::SessionInfo { .. }
            | ObservedEventKind::SubAgentStart { .. }
            | ObservedEventKind::SubAgentEnd { .. }
            | ObservedEventKind::LlmRequest { .. } => {
                // Session metadata and sub-agent boundaries are not represented
                // in the mock agent's session format; skip them
                SessionEntry::AgentMessage {
                    content: String::new(),
                    is_thinking: false,
                    timestamp,
                }
            }
        }
    }

    /// Get the timestamp of this entry.
    pub fn timestamp(&self) -> &str {
        match self {
            SessionEntry::UserMessage { timestamp, .. }
            | SessionEntry::ToolExecution { timestamp, .. }
            | SessionEntry::AgentMessage { timestamp, .. }
            | SessionEntry::FileModification { timestamp, .. }
            | SessionEntry::TerminalCommand { timestamp, .. } => timestamp,
        }
    }
}

/// Format a DateTime<Utc> as an ISO 8601 timestamp string.
fn format_timestamp(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Mock agent session writer implementation.
///
/// This writer generates session files in JSONL format, where each line is a
/// JSON object representing a session event. This format is simple, human-readable,
/// and easy to append to.
///
/// # Thread Safety
///
/// This type is `Send + Sync` and can be safely shared across threads.
#[derive(Debug, Clone, Default)]
pub struct MockAgentSessionWriter;

impl MockAgentSessionWriter {
    /// Create a new mock agent session writer.
    ///
    /// # Example
    ///
    /// ```rust
    /// use mock_agent::MockAgentSessionWriter;
    ///
    /// let writer = MockAgentSessionWriter::new();
    /// ```
    pub fn new() -> Self {
        Self
    }

    /// Serialize session entries to JSONL bytes.
    ///
    /// # Arguments
    ///
    /// * `entries` - Iterator of session entries to serialize
    ///
    /// # Returns
    ///
    /// A vector of bytes containing the JSONL content.
    fn entries_to_jsonl<'a>(
        &self,
        entries: impl Iterator<Item = &'a SessionEntry>,
    ) -> std::result::Result<Vec<u8>, serde_json::Error> {
        let mut bytes = Vec::new();

        for entry in entries {
            let json = serde_json::to_string(entry)?;
            bytes.extend_from_slice(json.as_bytes());
            bytes.push(b'\n');
        }

        Ok(bytes)
    }

    /// Parse a JSONL file into session entries.
    ///
    /// # Arguments
    ///
    /// * `content` - The JSONL content as a byte slice
    ///
    /// # Returns
    ///
    /// A vector of session entries parsed from the content.
    fn parse_jsonl(&self, content: &[u8]) -> std::result::Result<Vec<SessionEntry>, anyhow::Error> {
        let reader = BufReader::new(content);
        let mut entries = Vec::new();

        for (line_num, line_result) in reader.lines().enumerate() {
            let line = line_result?;
            if line.trim().is_empty() {
                continue;
            }

            let entry: SessionEntry = serde_json::from_str(&line).map_err(|e| {
                anyhow::anyhow!("Failed to parse JSONL line {}: {}", line_num + 1, e)
            })?;
            entries.push(entry);
        }

        Ok(entries)
    }
}

impl AgentSessionWriter for MockAgentSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::MockAgent
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        _session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        // Validate the event index
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {} is out of bounds (timeline has {} events)",
                up_to_event_index,
                timeline.len()
            )));
        }

        // Convert observed events to session entries
        let entries: Vec<SessionEntry> = timeline
            .events
            .iter()
            .take(up_to_event_index)
            .map(SessionEntry::from_observed_event)
            .collect();

        // Serialize to JSONL
        let bytes = self.entries_to_jsonl(entries.iter()).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize session entries: {}", e))
        })?;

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
        let entries = self.parse_jsonl(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        // Validate that the file has enough entries to match the timeline
        // We use the minimum of the requested index and available entries
        let entry_count = std::cmp::min(up_to_event_index, entries.len());

        // Also validate against the timeline if it has fewer events
        let actual_count = std::cmp::min(entry_count, timeline.len());

        // Trim to the specified event boundary
        let trimmed_entries: Vec<&SessionEntry> = entries.iter().take(actual_count).collect();

        // Serialize back to JSONL
        let bytes = self.entries_to_jsonl(trimmed_entries.into_iter()).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize trimmed session: {}", e))
        })?;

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
        // Create a user message entry
        let entry = SessionEntry::UserMessage {
            content: message.to_string(),
            timestamp: format_timestamp(Utc::now()),
        };

        // Serialize the entry
        let entry_json = serde_json::to_string(&entry).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize user message: {}", e))
        })?;

        // Append to the content (with newline)
        session_content.bytes.extend_from_slice(entry_json.as_bytes());
        session_content.bytes.push(b'\n');

        // Update the checksum
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);

        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // Mock agent stores sessions in ~/.mock-agent/sessions/
        let home = dirs_home();
        home.join(".mock-agent").join("sessions")
    }
}

/// Get the user's home directory.
///
/// Falls back to /tmp if home directory cannot be determined.
fn dirs_home() -> PathBuf {
    // Try to get home directory from environment
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{FileModificationType, ObservedEvent, ObservedEventKind, ToolResult};
    use std::path::PathBuf;

    /// Helper to create a test timeline with sample events.
    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "test-session-001".to_string(),
            PathBuf::from("/home/user/project"),
        );
        let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

        // Add a tool execution event
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "read_file".to_string(),
                args: serde_json::json!({"path": "src/main.rs"}),
                result: ToolResult::success("fn main() {}"),
                duration_ms: 15,
            },
            0,
        ));

        // Add an agent message event
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I found the main function.".to_string(),
                is_thinking: false,
            },
            100,
        ));

        // Add a file modification event
        timeline.push_event(ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::FileModification {
                path: PathBuf::from("src/lib.rs"),
                modification_type: FileModificationType::Modified,
                bytes_changed: 256,
            },
            200,
        ));

        // Add a terminal command event
        timeline.push_event(ObservedEvent::new(
            "event-004".to_string(),
            ObservedEventKind::TerminalCommand {
                command: "cargo".to_string(),
                args: vec!["test".to_string()],
                exit_code: Some(0),
                stdout_bytes: 1024,
                stderr_bytes: 0,
            },
            300,
        ));

        timeline
    }

    /// Test that MockAgentSessionWriter generates valid session files from an ObservedEventTimeline.
    #[test]
    fn test_mock_agent_session_writer_generation() {
        let writer = MockAgentSessionWriter::new();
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

        // Parse the content and verify the events
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(lines.len(), 4, "Should have 4 events");

        // Verify first event is a tool execution
        let first_event: SessionEntry =
            serde_json::from_str(lines[0]).expect("Failed to parse first event");
        match first_event {
            SessionEntry::ToolExecution { tool_name, .. } => {
                assert_eq!(tool_name, "read_file");
            }
            _ => panic!("Expected ToolExecution, got {:?}", first_event),
        }

        // Verify second event is an agent message
        let second_event: SessionEntry =
            serde_json::from_str(lines[1]).expect("Failed to parse second event");
        match second_event {
            SessionEntry::AgentMessage {
                content,
                is_thinking,
                ..
            } => {
                assert_eq!(content, "I found the main function.");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", second_event),
        }
    }

    /// Test that trimming to event index works correctly.
    #[test]
    fn test_session_writer_trim_to_event() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate full session first
        let full_content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate full session file");

        // Write to a temp file
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.jsonl");
        std::fs::write(&temp_file, &full_content.bytes).expect("Failed to write temp file");

        // Trim to first 2 events
        let trimmed = writer
            .trim_session_file(&temp_file, 2, &timeline)
            .expect("Failed to trim session file");

        // Verify trimmed content
        let trimmed_str = trimmed.as_str().expect("Trimmed content should be valid UTF-8");
        let lines: Vec<&str> = trimmed_str.lines().collect();
        assert_eq!(lines.len(), 2, "Should have 2 events after trimming");

        // Verify checksum is valid
        assert!(trimmed.verify_checksum());

        // Verify the trimmed events are the first two
        let first_event: SessionEntry =
            serde_json::from_str(lines[0]).expect("Failed to parse first event");
        assert!(matches!(first_event, SessionEntry::ToolExecution { .. }));

        let second_event: SessionEntry =
            serde_json::from_str(lines[1]).expect("Failed to parse second event");
        assert!(matches!(second_event, SessionEntry::AgentMessage { .. }));
    }

    /// Test that message injection works correctly.
    #[test]
    fn test_session_writer_inject_message() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate a session file
        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let original_len = content.len();
        let original_checksum = content.checksum.clone();

        // Inject a user message
        writer
            .inject_message(&mut content, "Please continue with the next step.")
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
        assert_eq!(lines.len(), 5, "Should have 5 events after injection");

        // Verify last event is the injected user message
        let last_event: SessionEntry =
            serde_json::from_str(lines[4]).expect("Failed to parse last event");
        match last_event {
            SessionEntry::UserMessage { content, .. } => {
                assert_eq!(content, "Please continue with the next step.");
            }
            _ => panic!("Expected UserMessage, got {:?}", last_event),
        }
    }

    /// Test generating session file with partial events.
    #[test]
    fn test_generate_partial_session() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session with only first event
        let content = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session file");

        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(lines.len(), 1, "Should have 1 event");
    }

    /// Test generating empty session file.
    #[test]
    fn test_generate_empty_session() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        // Generate session with no events
        let content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate empty session file");

        assert!(content.is_empty());
        assert!(content.verify_checksum());
    }

    /// Test error handling for out-of-bounds event index.
    #[test]
    fn test_generate_session_out_of_bounds() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        // Try to generate with index beyond timeline length
        let result = writer.generate_session_file(&timeline, 100, &timeline.session);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("out of bounds"));
    }

    /// Test file extension.
    #[test]
    fn test_file_extension() {
        let writer = MockAgentSessionWriter::new();
        assert_eq!(writer.file_extension(), "jsonl");
    }

    /// Test storage pattern.
    #[test]
    fn test_storage_pattern() {
        let writer = MockAgentSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));

        // Should end with .mock-agent/sessions
        // Use forward-slash normalization for cross-platform comparison
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        assert!(pattern_str.ends_with(".mock-agent/sessions"));
    }

    /// Test agent type.
    #[test]
    fn test_agent_type() {
        let writer = MockAgentSessionWriter::new();
        assert_eq!(writer.agent_type(), AgentType::MockAgent);
    }

    /// Test SessionEntry serialization round-trip.
    #[test]
    fn test_session_entry_serialization() {
        let entries = vec![
            SessionEntry::UserMessage {
                content: "Hello, agent!".to_string(),
                timestamp: "2025-01-01T12:00:00.000Z".to_string(),
            },
            SessionEntry::ToolExecution {
                tool_name: "bash".to_string(),
                args: serde_json::json!({"command": "ls -la"}),
                result: SessionToolResult {
                    content: "file1.txt\nfile2.txt".to_string(),
                    is_error: false,
                },
                timestamp: "2025-01-01T12:00:01.000Z".to_string(),
            },
            SessionEntry::AgentMessage {
                content: "I see two files.".to_string(),
                is_thinking: false,
                timestamp: "2025-01-01T12:00:02.000Z".to_string(),
            },
            SessionEntry::FileModification {
                path: "/tmp/test.txt".to_string(),
                modification_type: "created".to_string(),
                bytes_changed: 100,
                timestamp: "2025-01-01T12:00:03.000Z".to_string(),
            },
            SessionEntry::TerminalCommand {
                command: "cargo".to_string(),
                args: vec!["build".to_string()],
                exit_code: Some(0),
                timestamp: "2025-01-01T12:00:04.000Z".to_string(),
            },
        ];

        for entry in &entries {
            let json = serde_json::to_string(entry).expect("Failed to serialize");
            let deserialized: SessionEntry =
                serde_json::from_str(&json).expect("Failed to deserialize");
            assert_eq!(entry, &deserialized);
        }
    }

    /// Test timestamp extraction from SessionEntry.
    #[test]
    fn test_session_entry_timestamp() {
        let entry = SessionEntry::UserMessage {
            content: "test".to_string(),
            timestamp: "2025-01-01T12:00:00.000Z".to_string(),
        };
        assert_eq!(entry.timestamp(), "2025-01-01T12:00:00.000Z");
    }

    /// Test trimming with fewer entries than requested.
    #[test]
    fn test_trim_with_fewer_entries() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        // Create a file with only 2 entries
        let partial = writer
            .generate_session_file(&timeline, 2, &timeline.session)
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
        // Should get 2 entries (the minimum of file entries and requested)
        assert_eq!(lines.len(), 2);
    }

    /// Test trimming file that doesn't exist.
    #[test]
    fn test_trim_nonexistent_file() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        let result =
            writer.trim_session_file(Path::new("/nonexistent/path/session.jsonl"), 5, &timeline);

        assert!(result.is_err());
    }

    /// Test injecting message into empty session.
    #[test]
    fn test_inject_into_empty_session() {
        let writer = MockAgentSessionWriter::new();
        let timeline = create_test_timeline();

        let mut content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate empty session");

        assert!(content.is_empty());

        writer
            .inject_message(&mut content, "First message")
            .expect("Should inject into empty session");

        let content_str = content.as_str().expect("Should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(lines.len(), 1);

        let entry: SessionEntry = serde_json::from_str(lines[0]).expect("Should parse");
        assert!(matches!(entry, SessionEntry::UserMessage { .. }));
    }

    /// Test Default implementation.
    #[test]
    fn test_default() {
        let writer: MockAgentSessionWriter = Default::default();
        assert_eq!(writer.agent_type(), AgentType::MockAgent);
    }

    /// Test Clone implementation.
    #[test]
    fn test_clone() {
        let writer1 = MockAgentSessionWriter::new();
        let writer2 = writer1.clone();
        assert_eq!(writer1.agent_type(), writer2.agent_type());
    }
}
