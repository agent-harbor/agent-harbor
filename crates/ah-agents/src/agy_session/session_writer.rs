// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity session writer implementation.

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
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

/// A single line of `agy`'s `transcript.jsonl`.
///
/// Mirrors the format documented in
/// `docs/research/AntiGravity-Session-File-Format.md`, which was derived from
/// 44,481 real transcript entries. `step_index`, `source`, `type`, `status` and
/// `created_at` are present on every observed line; the rest are conditional.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AntiGravityTranscriptEntry {
    /// Monotonic index within the conversation. This is the only correlation
    /// handle `agy` provides — there are no tool-call ids.
    pub step_index: u64,
    pub source: AntiGravitySource,
    #[serde(rename = "type")]
    pub entry_type: AntiGravityStepType,
    pub status: AntiGravityStatus,
    /// RFC 3339, UTC, second precision (e.g. `2026-07-21T03:53:31Z`).
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<AntiGravityToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Who produced a transcript entry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AntiGravitySource {
    #[serde(rename = "SYSTEM")]
    System,
    #[serde(rename = "MODEL")]
    Model,
    #[serde(rename = "USER_EXPLICIT")]
    UserExplicit,
}

/// Terminal state of a transcript entry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AntiGravityStatus {
    #[serde(rename = "DONE")]
    Done,
    #[serde(rename = "RUNNING")]
    Running,
}

/// The `type` discriminator. Only the variants AH writes are enumerated;
/// everything else round-trips through [`AntiGravityStepType::Other`] so
/// trimming a real transcript never drops entries it does not model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum AntiGravityStepType {
    #[serde(rename = "USER_INPUT")]
    UserInput,
    #[serde(rename = "PLANNER_RESPONSE")]
    PlannerResponse,
    #[serde(rename = "RUN_COMMAND")]
    RunCommand,
    #[serde(rename = "VIEW_FILE")]
    ViewFile,
    #[serde(rename = "GREP_SEARCH")]
    GrepSearch,
    #[serde(rename = "CODE_ACTION")]
    CodeAction,
    #[serde(rename = "LIST_DIRECTORY")]
    ListDirectory,
    #[serde(rename = "GENERIC")]
    Generic,
    #[serde(rename = "ERROR_MESSAGE")]
    ErrorMessage,
    #[serde(rename = "SYSTEM_MESSAGE")]
    SystemMessage,
    #[serde(untagged)]
    Other(String),
}

/// A tool call inside a `PLANNER_RESPONSE`.
///
/// `agy` emits no id here — see the research spec. `args` values are
/// JSON-encoded strings on the wire; [`encode_tool_args`] reproduces that
/// double encoding so a written transcript is byte-compatible with a real one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AntiGravityToolCall {
    pub name: String,
    pub args: serde_json::Value,
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Map an AH tool name onto the transcript `type` `agy` uses for its result.
///
/// `agy` names result entries after the tool that produced them rather than
/// using one shared "tool result" type, so a faithful transcript must pick the
/// matching discriminator. Unrecognized tools fall back to `GENERIC`, which is
/// what `agy` itself uses for unclassified results.
fn result_step_type(tool_name: &str) -> AntiGravityStepType {
    match tool_name {
        "run_command" => AntiGravityStepType::RunCommand,
        "view_file" => AntiGravityStepType::ViewFile,
        "grep_search" => AntiGravityStepType::GrepSearch,
        "list_dir" => AntiGravityStepType::ListDirectory,
        "write_to_file" | "replace_file_content" | "multi_replace_file_content" => {
            AntiGravityStepType::CodeAction
        }
        _ => AntiGravityStepType::Generic,
    }
}

/// Re-apply `agy`'s double encoding of `tool_calls[].args`.
///
/// The wire format stores every argument value as a JSON-encoded *string*, so
/// a boolean becomes `"false"` and a string keeps its own quotes. Writing plain
/// values here would produce a transcript `agy` and our own watcher disagree on.
fn encode_tool_args(args: &serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Object(map) = args else {
        return args.clone();
    };

    serde_json::Value::Object(
        map.iter()
            .map(|(key, value)| {
                let encoded = match value {
                    serde_json::Value::String(s) => serde_json::Value::String(
                        serde_json::to_string(s).unwrap_or_else(|_| s.clone()),
                    ),
                    other => serde_json::Value::String(
                        serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
                    ),
                };
                (key.clone(), encoded)
            })
            .collect(),
    )
}

/// Format a timestamp the way `agy` writes `created_at`.
fn format_created_at(when: chrono::DateTime<chrono::Utc>) -> String {
    when.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Wrap a prompt in the `<USER_REQUEST>` envelope `agy` expects on user turns.
///
/// The watcher unwraps this on read, so a fork written by AH and re-read by AH
/// round-trips to the original prompt, and `agy` itself sees the shape it
/// writes for real user input.
fn wrap_user_request(content: &str) -> String {
    format!("<USER_REQUEST>\n{content}\n</USER_REQUEST>")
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
    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]): it keeps thinking on
    /// its planner response and skips the observed side effects that map to no step.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
        WriterLoss::DanglingToolCall,
    ];

    /// How this writer handles a dangling tool call (`ToolResult::no_result`):
    /// it drops it, as the registry declares `agy` does (`DropDanglingCall`;
    /// the registry names no version or method for it). It never writes a
    /// result the tool did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling = DanglingCallHandling::Dropped;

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
        let mut entries: Vec<AntiGravityTranscriptEntry> = Vec::new();

        // `step_index` must be dense and monotonic: it is the sole correlation
        // handle between a PLANNER_RESPONSE and the result entry that follows
        // it, so each entry takes its index from its own output position
        // (`entries.len()`), not from the event index — events that produce no
        // entry must not leave gaps.
        for event in timeline.events.iter().take(up_to_event_index) {
            let created_at = format_created_at(event.started_at);

            match &event.kind {
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    // Thinking is a field on the assistant turn, not a turn of
                    // its own. Attach it to the pending PLANNER_RESPONSE when
                    // one is open, otherwise open a thinking-only turn so the
                    // reasoning is not silently dropped.
                    if *is_thinking {
                        match entries.last_mut() {
                            Some(last)
                                if last.entry_type == AntiGravityStepType::PlannerResponse
                                    && last.thinking.is_none() =>
                            {
                                last.thinking = Some(content.clone());
                            }
                            _ => entries.push(AntiGravityTranscriptEntry {
                                step_index: entries.len() as u64,
                                source: AntiGravitySource::Model,
                                entry_type: AntiGravityStepType::PlannerResponse,
                                status: AntiGravityStatus::Done,
                                created_at,
                                content: None,
                                thinking: Some(content.clone()),
                                tool_calls: None,
                                error: None,
                            }),
                        }
                        continue;
                    }

                    entries.push(AntiGravityTranscriptEntry {
                        step_index: entries.len() as u64,
                        source: AntiGravitySource::Model,
                        entry_type: AntiGravityStepType::PlannerResponse,
                        status: AntiGravityStatus::Done,
                        created_at,
                        content: Some(content.clone()),
                        thinking: None,
                        tool_calls: None,
                        error: None,
                    });
                }

                // A dangling call is dropped (`Self::DANGLING_TOOL_CALLS`).
                ObservedEventKind::ToolExecution { result, .. } if result.is_no_result() => {}

                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    // A tool call is a PLANNER_RESPONSE carrying `tool_calls`,
                    // immediately followed by a result entry typed after the
                    // tool. The watcher pairs them by adjacency.
                    entries.push(AntiGravityTranscriptEntry {
                        step_index: entries.len() as u64,
                        source: AntiGravitySource::Model,
                        entry_type: AntiGravityStepType::PlannerResponse,
                        status: AntiGravityStatus::Done,
                        created_at: created_at.clone(),
                        content: None,
                        thinking: None,
                        tool_calls: Some(vec![AntiGravityToolCall {
                            name: tool_name.clone(),
                            args: encode_tool_args(args),
                        }]),
                        error: None,
                    });

                    let completed_at = event
                        .completed_at
                        .map(format_created_at)
                        .unwrap_or_else(|| created_at.clone());

                    entries.push(AntiGravityTranscriptEntry {
                        step_index: entries.len() as u64,
                        source: AntiGravitySource::Model,
                        entry_type: if result.is_error {
                            AntiGravityStepType::ErrorMessage
                        } else {
                            result_step_type(tool_name)
                        },
                        status: AntiGravityStatus::Done,
                        created_at: completed_at,
                        content: Some(result.content.clone()),
                        thinking: None,
                        tool_calls: None,
                        error: result.is_error.then(|| result.content.clone()),
                    });
                }

                ObservedEventKind::UserMessage { content } => {
                    entries.push(AntiGravityTranscriptEntry {
                        step_index: entries.len() as u64,
                        source: AntiGravitySource::UserExplicit,
                        entry_type: AntiGravityStepType::UserInput,
                        status: AntiGravityStatus::Done,
                        created_at,
                        content: Some(wrap_user_request(content)),
                        thinking: None,
                        tool_calls: None,
                        error: None,
                    });
                }

                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {
                    // No transcript representation in agy's format.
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

        // Derive the cut point from the same mapping that writes the file
        // rather than re-deriving it with a parallel match. The event → entry
        // ratio is not fixed (a thinking event folds into the preceding
        // PLANNER_RESPONSE when one is open, and emits its own entry when it is
        // not), so any duplicated counting logic silently drifts.
        let expected_entries_count = self.events_to_entries(timeline, up_to_event_index).len();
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
        // Continue the transcript's numbering rather than restarting at 0: the
        // watcher pairs calls and results by step index, so a duplicate index
        // would mis-correlate the injected turn with a prior tool call.
        let next_step_index = session_content
            .bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .count() as u64;

        let user_entry = AntiGravityTranscriptEntry {
            step_index: next_step_index,
            source: AntiGravitySource::UserExplicit,
            entry_type: AntiGravityStepType::UserInput,
            status: AntiGravityStatus::Done,
            created_at: format_created_at(chrono::Utc::now()),
            content: Some(wrap_user_request(message)),
            thinking: None,
            tool_calls: None,
            error: None,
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

    /// `agy` keeps transcripts under its brain directory, one directory per
    /// conversation id, with the transcript itself at
    /// `<conversation-id>/.system_generated/logs/transcript.jsonl`. The
    /// conversation id is not known at pattern time, so this returns the root
    /// the forker joins the id onto. `GEMINI_DIR` is honoured because the
    /// launcher sets it when projecting a synthetic home.
    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        std::env::var("GEMINI_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| dirs_home().join(".gemini"))
            .join("antigravity-cli")
            .join("brain")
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
    #[serial_test::parallel(env)]
    fn test_antigravity_session_writer_generation() {
        let writer = AntiGravitySessionWriter::new();
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .unwrap();

        assert_eq!(content.mime_type, "application/x-jsonlines");
        assert!(content.verify_checksum());

        let entries = writer.parse_jsonl(&content.bytes).unwrap();
        // USER_INPUT, PLANNER_RESPONSE (text), PLANNER_RESPONSE (tool_calls),
        // and the tool-result entry typed after the tool that ran.
        assert_eq!(entries.len(), 4);

        // step_index must be dense and monotonic: it is the only handle the
        // watcher has for pairing a call with its result.
        for (position, entry) in entries.iter().enumerate() {
            assert_eq!(entry.step_index, position as u64);
        }

        assert_eq!(entries[0].entry_type, AntiGravityStepType::UserInput);
        assert_eq!(entries[0].source, AntiGravitySource::UserExplicit);
        // The prompt is written inside the <USER_REQUEST> envelope agy uses.
        assert_eq!(
            entries[0].content.as_deref(),
            Some("<USER_REQUEST>\nHello AntiGravity\n</USER_REQUEST>")
        );

        assert_eq!(entries[1].entry_type, AntiGravityStepType::PlannerResponse);
        assert_eq!(entries[1].source, AntiGravitySource::Model);
        assert_eq!(
            entries[1].content.as_deref(),
            Some("Let me check the files.")
        );
        assert!(entries[1].tool_calls.is_none());

        let calls = entries[2].tool_calls.as_ref().expect("tool call entry");
        assert_eq!(entries[2].entry_type, AntiGravityStepType::PlannerResponse);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "edit_file");
        // agy double-encodes every arg value, so "main.rs" is written with its
        // own quotes embedded in the string.
        assert_eq!(calls[0].args["path"], serde_json::json!("\"main.rs\""));

        // edit_file is not one of agy's named result types, so the result entry
        // falls back to GENERIC.
        assert_eq!(entries[3].entry_type, AntiGravityStepType::Generic);
        assert_eq!(entries[3].content.as_deref(), Some("modified"));
        assert!(entries[3].error.is_none());
    }

    /// The writer's output must parse back through the watcher that reads real
    /// agy transcripts — otherwise a forked session is unreadable by AH itself.
    #[test]
    #[serial_test::parallel(env)]
    fn e2e_agy_session_writer_round_trip() {
        let writer = AntiGravitySessionWriter::new();
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .unwrap();

        let watcher = crate::session_watchers::AntiGravitySessionWatcher::new(PathBuf::from(
            "transcript.jsonl",
        ));

        let mut kinds = Vec::new();
        for line in String::from_utf8(content.bytes.clone()).unwrap().lines() {
            if line.trim().is_empty() {
                continue;
            }
            for event in
                watcher.parse_entry_for_test(0, line).expect("watcher parses writer output")
            {
                kinds.push(event.entry_type);
            }
        }

        // The user prompt survives the <USER_REQUEST> envelope round trip.
        assert!(matches!(
            &kinds[0],
            crate::session_watchers::SessionEntryType::UserMessage { content }
                if content == "Hello AntiGravity"
        ));
        assert!(matches!(
            &kinds[1],
            crate::session_watchers::SessionEntryType::AgentMessage { content, is_thinking }
                if content == "Let me check the files." && !is_thinking
        ));
        // The tool call decodes back to the plain value despite agy's double
        // encoding on the wire.
        assert!(matches!(
            &kinds[2],
            crate::session_watchers::SessionEntryType::ToolUse { tool_name, args, .. }
                if tool_name == "edit_file" && args["path"] == "main.rs"
        ));
        assert!(matches!(
            &kinds[3],
            crate::session_watchers::SessionEntryType::ToolResult { content, is_error, .. }
                if content == "modified" && !is_error
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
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
        assert_eq!(entries[0].entry_type, AntiGravityStepType::UserInput);
        assert_eq!(entries[1].entry_type, AntiGravityStepType::PlannerResponse);
        assert_eq!(
            entries[1].content.as_deref(),
            Some("Let me check the files.")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
        assert_eq!(entries[4].entry_type, AntiGravityStepType::UserInput);
        assert_eq!(entries[4].source, AntiGravitySource::UserExplicit);
        assert_eq!(
            entries[4].content.as_deref(),
            Some("<USER_REQUEST>\nAnd then what?\n</USER_REQUEST>")
        );
        // The injected turn continues the numbering so it cannot collide with
        // an existing step index and mis-correlate against a prior tool call.
        assert_eq!(entries[4].step_index, 4);
    }
}
