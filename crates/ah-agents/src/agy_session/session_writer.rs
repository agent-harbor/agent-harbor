// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity session writer implementation.

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// MIME type for JSONL files.
const JSONL_MIME_TYPE: &str = "application/x-jsonlines";

/// File extension for AntiGravity session files.
const FILE_EXTENSION: &str = "jsonl";

// ============================================================================
// Data Structures for AntiGravity Session Format
// ============================================================================

/// AntiGravity transcript entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum AntiGravityTranscriptEntry {
    #[serde(rename = "user")]
    User { content: String },
    #[serde(rename = "assistant")]
    Assistant {
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_calls: Option<Vec<AntiGravityToolCall>>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        output: String,
        is_error: bool,
    },
}

/// AntiGravity tool call structure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AntiGravityToolCall {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Generate a unique tool call ID in the AntiGravity format.
fn generate_tool_call_id() -> String {
    let uuid = uuid::Uuid::new_v4();
    let hex = uuid.as_simple().to_string();
    format!("call_{}", &hex[..12])
}

/// Get the user's home directory.
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

// ============================================================================
// AntiGravity Session Writer Implementation
// ============================================================================

/// AntiGravity session writer implementation.
#[derive(Debug, Clone, Default)]
pub struct AntiGravitySessionWriter;

impl AntiGravitySessionWriter {
    /// Create a new AntiGravity session writer.
    pub fn new() -> Self {
        Self
    }

    /// Serialize a transcript entry to JSONL bytes.
    fn serialize_line(
        entry: &AntiGravityTranscriptEntry,
    ) -> std::result::Result<String, serde_json::Error> {
        let mut json = serde_json::to_string(entry)?;
        json.push('\n');
        Ok(json)
    }

    /// Parse a JSONL file into transcript entries.
    fn parse_jsonl(
        &self,
        content: &[u8],
    ) -> std::result::Result<Vec<AntiGravityTranscriptEntry>, anyhow::Error> {
        let reader = BufReader::new(content);
        let mut entries = Vec::new();

        for (line_num, line_result) in reader.lines().enumerate() {
            let line = line_result?;
            if line.trim().is_empty() {
                continue;
            }

            let entry: AntiGravityTranscriptEntry = serde_json::from_str(&line).map_err(|e| {
                anyhow::anyhow!(
                    "Failed to parse transcript entry at line {}: {}",
                    line_num + 1,
                    e
                )
            })?;
            entries.push(entry);
        }

        Ok(entries)
    }

    /// Convert observed events to AntiGravity transcript entries.
    fn events_to_entries(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
    ) -> Vec<AntiGravityTranscriptEntry> {
        let mut entries = Vec::new();

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    // AntiGravity watcher skips thinking blocks
                    if *is_thinking {
                        continue;
                    }

                    entries.push(AntiGravityTranscriptEntry::Assistant {
                        content: Some(content.clone()),
                        tool_calls: None,
                    });
                }

                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let tool_id = generate_tool_call_id();

                    entries.push(AntiGravityTranscriptEntry::Assistant {
                        content: None,
                        tool_calls: Some(vec![AntiGravityToolCall {
                            id: tool_id.clone(),
                            name: tool_name.clone(),
                            args: args.clone(),
                        }]),
                    });

                    entries.push(AntiGravityTranscriptEntry::ToolResult {
                        tool_use_id: tool_id,
                        output: result.content.clone(),
                        is_error: result.is_error,
                    });
                }

                ObservedEventKind::UserMessage { content } => {
                    entries.push(AntiGravityTranscriptEntry::User {
                        content: content.clone(),
                    });
                }

                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {
                    // These event types don't directly map to AntiGravity transcript entries
                    continue;
                }
            }
        }

        entries
    }
}

impl AgentSessionWriter for AntiGravitySessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::AntiGravity
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        _session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {} is out of bounds (timeline has {} events)",
                up_to_event_index,
                timeline.len()
            )));
        }

        let entries = self.events_to_entries(timeline, up_to_event_index);

        let mut bytes = Vec::new();
        for entry in &entries {
            let entry_json = Self::serialize_line(entry).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize entry: {}", e))
            })?;
            bytes.extend_from_slice(entry_json.as_bytes());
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
        let content = std::fs::read(original_path).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to read session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        let entries = self.parse_jsonl(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        // Calculate expected entries count up to the event index
        let mut expected_entries_count = 0;
        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::AgentMessage { is_thinking, .. } => {
                    if !*is_thinking {
                        expected_entries_count += 1;
                    }
                }
                ObservedEventKind::ToolExecution { .. } => {
                    expected_entries_count += 2;
                }
                ObservedEventKind::UserMessage { .. } => {
                    expected_entries_count += 1;
                }
                _ => {}
            }
        }

        let actual_count = std::cmp::min(expected_entries_count, entries.len());

        let mut bytes = Vec::new();
        for entry in entries.iter().take(actual_count) {
            let entry_json = Self::serialize_line(entry).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize entry: {}", e))
            })?;
            bytes.extend_from_slice(entry_json.as_bytes());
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
        let user_entry = AntiGravityTranscriptEntry::User {
            content: message.to_string(),
        };

        let entry_json = Self::serialize_line(&user_entry).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize user message: {}", e))
        })?;

        session_content.bytes.extend_from_slice(entry_json.as_bytes());
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);

        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        let home = dirs_home();
        home.join(".antigravity").join("sessions")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ToolResult as AhToolResult};

    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "test-session-001".to_string(),
            PathBuf::from("/home/user/project"),
        );

        let mut timeline = ObservedEventTimeline::new(AgentType::AntiGravity, metadata);

        // 1. User message
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::UserMessage {
                content: "Hello AntiGravity".to_string(),
            },
            0,
        ));

        // 2. Agent message
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Let me check the files.".to_string(),
                is_thinking: false,
            },
            10,
        ));

        // 3. Tool execution
        timeline.push_event(ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "edit_file".to_string(),
                args: serde_json::json!({
                    "path": "main.rs"
                }),
                result: AhToolResult::success("modified"),
                duration_ms: 20,
            },
            20,
        ));

        timeline
    }

    #[test]
    fn test_antigravity_session_writer_generation() {
        let writer = AntiGravitySessionWriter::new();
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .unwrap();

        assert_eq!(content.mime_type, "application/x-jsonlines");
        assert!(content.verify_checksum());

        let entries = writer.parse_jsonl(&content.bytes).unwrap();
        // 1 user entry, 1 assistant text entry, 1 assistant tool call entry, 1 tool result entry = 4 total
        assert_eq!(entries.len(), 4);

        assert_eq!(
            entries[0],
            AntiGravityTranscriptEntry::User {
                content: "Hello AntiGravity".to_string()
            }
        );
        assert_eq!(
            entries[1],
            AntiGravityTranscriptEntry::Assistant {
                content: Some("Let me check the files.".to_string()),
                tool_calls: None
            }
        );

        if let AntiGravityTranscriptEntry::Assistant {
            content,
            tool_calls,
        } = &entries[2]
        {
            assert!(content.is_none());
            assert!(tool_calls.is_some());
            let calls = tool_calls.as_ref().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].name, "edit_file");
            assert_eq!(calls[0].args["path"], "main.rs");
        } else {
            panic!("Expected assistant tool call entry");
        }

        if let AntiGravityTranscriptEntry::ToolResult {
            tool_use_id,
            output,
            is_error,
        } = &entries[3]
        {
            assert!(!tool_use_id.is_empty());
            assert_eq!(output, "modified");
            assert!(!is_error);
        } else {
            panic!("Expected tool result entry");
        }
    }

    #[test]
    fn test_antigravity_session_writer_trim() {
        let writer = AntiGravitySessionWriter::new();
        let timeline = create_test_timeline();

        let full_content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .unwrap();

        let temp_dir = tempfile::tempdir().unwrap();
        let temp_file = temp_dir.path().join("transcript.jsonl");
        std::fs::write(&temp_file, &full_content.bytes).unwrap();

        // Trim up to event index 2 (UserMessage + AgentMessage, excluding ToolExecution)
        let trimmed_content = writer.trim_session_file(&temp_file, 2, &timeline).unwrap();

        let entries = writer.parse_jsonl(&trimmed_content.bytes).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            AntiGravityTranscriptEntry::User {
                content: "Hello AntiGravity".to_string()
            }
        );
        assert_eq!(
            entries[1],
            AntiGravityTranscriptEntry::Assistant {
                content: Some("Let me check the files.".to_string()),
                tool_calls: None
            }
        );
    }

    #[test]
    fn test_antigravity_session_writer_inject() {
        let writer = AntiGravitySessionWriter::new();
        let timeline = create_test_timeline();

        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .unwrap();

        writer.inject_message(&mut content, "And then what?").unwrap();

        assert!(content.verify_checksum());
        let entries = writer.parse_jsonl(&content.bytes).unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(
            entries[4],
            AntiGravityTranscriptEntry::User {
                content: "And then what?".to_string()
            }
        );
    }
}
