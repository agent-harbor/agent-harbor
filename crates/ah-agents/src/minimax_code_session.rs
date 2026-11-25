// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code session writer (MiniMax Code campaign M10).
//!
//! [`MinimaxCodeSessionWriter`] produces a session's `messages.jsonl`: from an
//! observed timeline ([`AgentSessionWriter::generate_session_file`]), or by
//! trimming a recorded file at an event boundary
//! ([`AgentSessionWriter::trim_session_file`]). The format is in
//! `docs/research/MiniMax-Code-Session-File-Format.md`.
//!
//! `messages.jsonl` is the model-facing history (measured against 0.7.6): a
//! trimmed file is what the resumed turn sends, whatever
//! `runtime-state.sqlite` still lists, so a session trimmed **in place**
//! (same session id) resumes at the trimmed point. Registering a trimmed copy
//! under a **new** id also needs two rows in that database, and the
//! foreign-SQLite hardening refuses the store
//! (`issues/2026-11-25-the-foreign-sqlite-hardening-refuses-minimax-codes-runtime-state-store.org`);
//! until that is decided, the writer has no production forker registration.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use serde_json::{Value, json};

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};

const JSONL_MIME_TYPE: &str = "application/x-jsonlines";

/// MiniMax Code session writer.
#[derive(Debug, Clone, Default)]
pub struct MinimaxCodeSessionWriter;

/// A fresh hex id (32 lowercase hex digits).
fn hex_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl MinimaxCodeSessionWriter {
    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]).
    /// Thinking is left out: MiniMax Code replays history to an Anthropic
    /// Messages endpoint, which refuses a thinking block without the
    /// provider's signature, and the timeline carries none.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::Thinking,
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
        WriterLoss::DanglingToolCall,
    ];

    /// A dangling tool call is dropped: no capture shows the form MiniMax
    /// Code records for an interrupted call, and the writer never writes a
    /// result the tool did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling = DanglingCallHandling::Dropped;

    pub fn new() -> Self {
        Self
    }

    fn user_record(content: &str, turn_id: &str) -> Value {
        json!({
            "message_id": format!("msg-user-v1-{}", hex_id()),
            "turn_id": turn_id,
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": content }],
                "timestamp": now_ms(),
            }
        })
    }

    fn assistant_record(
        blocks: Vec<Value>,
        stop_reason: &str,
        turn_id: &str,
        model: &str,
    ) -> Value {
        json!({
            "message_id": format!("msg-{}", hex_id()),
            "turn_id": turn_id,
            "message": {
                "role": "assistant",
                "content": blocks,
                "api": "anthropic-messages",
                "model": model,
                "stopReason": stop_reason,
                "timestamp": now_ms(),
            }
        })
    }

    fn tool_result_record(
        tool_id: &str,
        tool_name: &str,
        content: &str,
        is_error: bool,
        turn_id: &str,
    ) -> Value {
        json!({
            "message_id": format!("msg-{}", hex_id()),
            "turn_id": turn_id,
            "message": {
                "role": "toolResult",
                "toolCallId": tool_id,
                "toolName": tool_name,
                "content": [{ "type": "text", "text": content }],
                "isError": is_error,
                "timestamp": now_ms(),
            }
        })
    }

    fn model(metadata: &SessionMetadata) -> String {
        metadata
            .model
            .clone()
            .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("minimax"))
    }

    /// The records for the first `up_to_event_index` events of `timeline`.
    /// A user message opens a new turn; consecutive assistant text becomes
    /// one assistant message per event; a completed tool execution becomes
    /// a `toolCall` message and its `toolResult`.
    fn timeline_records(
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        metadata: &SessionMetadata,
    ) -> Vec<Value> {
        let model = Self::model(metadata);
        let mut turn_id = format!("turn_ah_{}", &hex_id()[..12]);
        let mut records = Vec::new();
        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::UserMessage { content } => {
                    turn_id = format!("turn_ah_{}", &hex_id()[..12]);
                    records.push(Self::user_record(content, &turn_id));
                }
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking: false,
                } => {
                    records.push(Self::assistant_record(
                        vec![json!({ "type": "text", "text": content })],
                        "stop",
                        &turn_id,
                        &model,
                    ));
                }
                // Thinking: `Self::HISTORY_LOSSES`.
                ObservedEventKind::AgentMessage {
                    is_thinking: true, ..
                } => {}
                // A dangling call is dropped (`Self::DANGLING_TOOL_CALLS`).
                ObservedEventKind::ToolExecution { result, .. } if result.is_no_result() => {}
                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let tool_id = format!("toolu_ah_{}", hex_id());
                    records.push(Self::assistant_record(
                        vec![json!({
                            "type": "toolCall",
                            "id": tool_id,
                            "name": tool_name,
                            "arguments": args,
                        })],
                        "toolUse",
                        &turn_id,
                        &model,
                    ));
                    records.push(Self::tool_result_record(
                        &tool_id,
                        tool_name,
                        &result.content,
                        result.is_error,
                        &turn_id,
                    ));
                }
                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {}
            }
        }
        records
    }

    /// The number of conversation events (user messages, assistant text and
    /// thinking, tool executions) among the first `up_to_event_index` events
    /// of `timeline`: what a trim of the recorded file keeps.
    fn conversation_events(timeline: &ObservedEventTimeline, up_to_event_index: usize) -> usize {
        timeline
            .events
            .iter()
            .take(up_to_event_index)
            .filter(|event| {
                matches!(
                    event.kind,
                    ObservedEventKind::UserMessage { .. }
                        | ObservedEventKind::AgentMessage { .. }
                        | ObservedEventKind::ToolExecution { .. }
                )
            })
            .count()
    }

    /// Parse `messages.jsonl` bytes into records (blank lines skipped).
    pub fn parse_jsonl(content: &[u8]) -> anyhow::Result<Vec<Value>> {
        let mut records = Vec::new();
        for (number, line) in BufReader::new(content).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let record: Value = serde_json::from_str(&line)
                .map_err(|e| anyhow::anyhow!("messages.jsonl line {}: {e}", number + 1))?;
            if record.get("message").and_then(|m| m.get("role")).is_none() {
                anyhow::bail!("messages.jsonl line {} has no message role", number + 1);
            }
            records.push(record);
        }
        Ok(records)
    }

    /// Keep the first `keep` conversation events of `records`, counted as
    /// the session watcher converts them (a user record with text is one, an
    /// assistant text or thinking block one, a tool call one; a tool result
    /// belongs to its call). An assistant record is cut at the block where
    /// the count runs out; a kept call whose result falls after the cut is
    /// dropped (`Self::DANGLING_TOOL_CALLS`), and so is an assistant record
    /// left with no block.
    pub fn trim_records(records: &[Value], keep: usize) -> Vec<Value> {
        let mut remaining = keep;
        let mut kept: Vec<Value> = Vec::new();
        let mut kept_calls: std::collections::HashSet<String> = Default::default();
        let mut answered: std::collections::HashSet<String> = Default::default();
        for record in records {
            let message = &record["message"];
            match message["role"].as_str() {
                Some("user") => {
                    let has_text = match &message["content"] {
                        Value::String(s) => !s.trim().is_empty(),
                        Value::Array(blocks) => blocks.iter().any(|b| {
                            b["type"] == "text"
                                && b["text"].as_str().is_some_and(|t| !t.trim().is_empty())
                        }),
                        _ => false,
                    };
                    if has_text {
                        if remaining == 0 {
                            break;
                        }
                        remaining -= 1;
                    }
                    kept.push(record.clone());
                }
                Some("assistant") => {
                    if remaining == 0 {
                        break;
                    }
                    let blocks = message["content"].as_array().cloned().unwrap_or_default();
                    let mut cut = Vec::new();
                    for block in blocks {
                        let counts = match block["type"].as_str() {
                            Some("text") => {
                                block["text"].as_str().is_some_and(|t| !t.trim().is_empty())
                            }
                            Some("thinking") => {
                                block["thinking"].as_str().is_some_and(|t| !t.trim().is_empty())
                            }
                            Some("toolCall") => true,
                            _ => false,
                        };
                        if counts {
                            if remaining == 0 {
                                break;
                            }
                            remaining -= 1;
                        }
                        if block["type"] == "toolCall" {
                            if let Some(id) = block["id"].as_str() {
                                kept_calls.insert(id.to_string());
                            }
                        }
                        cut.push(block);
                    }
                    let mut record = record.clone();
                    record["message"]["content"] = Value::Array(cut);
                    kept.push(record);
                }
                Some("toolResult") => {
                    let id = message["toolCallId"].as_str().unwrap_or_default();
                    if kept_calls.contains(id) {
                        answered.insert(id.to_string());
                        kept.push(record.clone());
                    }
                }
                _ => kept.push(record.clone()),
            }
        }
        // Drop calls whose results were cut, then empty assistant records.
        kept.into_iter()
            .filter_map(|mut record| {
                if record["message"]["role"] == "assistant" {
                    if let Some(blocks) = record["message"]["content"].as_array_mut() {
                        blocks.retain(|b| {
                            b["type"] != "toolCall"
                                || b["id"].as_str().is_some_and(|id| answered.contains(id))
                        });
                        if blocks.is_empty() {
                            return None;
                        }
                    }
                }
                Some(record)
            })
            .collect()
    }

    fn records_to_bytes(records: &[Value]) -> AhResult<Vec<u8>> {
        let mut bytes = Vec::new();
        for record in records {
            let line = serde_json::to_string(record).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize a MiniMax Code record: {e}"))
            })?;
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        Ok(bytes)
    }

    /// The data directory a launch uses: `MINIMAX_DATA_DIR`, else `~/.minimax`.
    fn data_dir() -> PathBuf {
        std::env::var_os("MINIMAX_DATA_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                ah_core::user_home::resolve_os_account_home()
                    .unwrap_or_default()
                    .join(".minimax")
            })
    }
}

impl AgentSessionWriter for MinimaxCodeSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::MinimaxCode
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {up_to_event_index} is out of bounds (timeline has {} events)",
                timeline.len()
            )));
        }
        let records = Self::timeline_records(timeline, up_to_event_index, session_metadata);
        Ok(SessionFileContent::with_auto_checksum(
            Self::records_to_bytes(&records)?,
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
                "Failed to read session file '{}': {e}",
                original_path.display()
            ))
        })?;
        let records = Self::parse_jsonl(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {e}",
                original_path.display()
            ))
        })?;
        let keep =
            Self::conversation_events(timeline, std::cmp::min(up_to_event_index, timeline.len()));
        let trimmed = Self::trim_records(&records, keep);
        Ok(SessionFileContent::with_auto_checksum(
            Self::records_to_bytes(&trimmed)?,
            JSONL_MIME_TYPE,
        ))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        let turn_id = format!("turn_ah_{}", &hex_id()[..12]);
        let bytes = Self::records_to_bytes(&[Self::user_record(message, &turn_id)])?;
        session_content.bytes.extend_from_slice(&bytes);
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        "jsonl"
    }

    /// A staging path in the data directory. A file written here is not a
    /// session `mcode` lists: resuming it needs the session directory and
    /// database rows (see the module docs).
    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        Self::data_dir()
            .join("v2")
            .join("sessions")
            .join("forked")
            .join("messages.jsonl")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::observed_events::{ObservedEvent, ToolResult};

    const FIXTURE: &str = include_str!("../tests/fixtures/minimax-code/0.7.6/tools/messages.jsonl");

    fn timeline(kinds: Vec<ObservedEventKind>) -> ObservedEventTimeline {
        let metadata = SessionMetadata::new("mvs_test".to_string(), PathBuf::from("/work"));
        let mut timeline = ObservedEventTimeline::new(AgentType::MinimaxCode, metadata);
        for (i, kind) in kinds.into_iter().enumerate() {
            timeline.push_event(ObservedEvent::new(format!("e{i}"), kind, i as u64));
        }
        timeline
    }

    fn roles(bytes: &[u8]) -> Vec<String> {
        MinimaxCodeSessionWriter::parse_jsonl(bytes)
            .unwrap()
            .iter()
            .map(|r| r["message"]["role"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn test_minimax_code_session_writer_generates_resumable_records() {
        let writer = MinimaxCodeSessionWriter::new();
        let tl = timeline(vec![
            ObservedEventKind::UserMessage {
                content: "hi".into(),
            },
            ObservedEventKind::AgentMessage {
                content: "thinking…".into(),
                is_thinking: true,
            },
            ObservedEventKind::ToolExecution {
                tool_name: "bash".into(),
                args: json!({"command": "ls"}),
                result: ToolResult::success("a\nb".to_string()),
                duration_ms: 1,
            },
            ObservedEventKind::AgentMessage {
                content: "done".into(),
                is_thinking: false,
            },
        ]);
        let content = writer.generate_session_file(&tl, tl.len(), &tl.session).unwrap();
        assert_eq!(
            roles(&content.bytes),
            ["user", "assistant", "toolResult", "assistant"]
        );
        let records = MinimaxCodeSessionWriter::parse_jsonl(&content.bytes).unwrap();
        let call = &records[1]["message"]["content"][0];
        assert_eq!(call["type"], "toolCall");
        assert_eq!(
            records[2]["message"]["toolCallId"], call["id"],
            "the result names its call"
        );
        assert_eq!(records[0]["turn_id"], records[3]["turn_id"], "one turn");
        // The session watcher reads the generated file back as the timeline.
        let watcher =
            crate::session_watchers::MinimaxCodeSessionWatcher::new(PathBuf::from("m.jsonl"));
        let events: Vec<_> = content
            .as_str()
            .unwrap()
            .lines()
            .enumerate()
            .flat_map(|(i, l)| watcher.parse_entry(i as u64, l).unwrap())
            .collect();
        assert_eq!(
            events.len(),
            4,
            "user, tool use, tool result, text (thinking dropped)"
        );

        let mut injected = writer.generate_session_file(&tl, 1, &tl.session).unwrap();
        writer.inject_message(&mut injected, "next").unwrap();
        assert_eq!(roles(&injected.bytes), ["user", "user"]);
        assert!(writer.generate_session_file(&tl, tl.len() + 1, &tl.session).is_err());
    }

    #[test]
    fn test_minimax_code_session_writer_trims_the_captured_session() {
        let records = MinimaxCodeSessionWriter::parse_jsonl(FIXTURE.as_bytes()).unwrap();
        // user, tool call, (result), text: 3 conversation events.
        let all = MinimaxCodeSessionWriter::trim_records(&records, 3);
        assert_eq!(all.len(), 4);
        let to_call = MinimaxCodeSessionWriter::trim_records(&records, 2);
        assert_eq!(
            to_call
                .iter()
                .map(|r| r["message"]["role"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["user", "assistant", "toolResult"]
        );
        let to_prompt = MinimaxCodeSessionWriter::trim_records(&records, 1);
        assert_eq!(to_prompt.len(), 1);
        assert!(MinimaxCodeSessionWriter::trim_records(&records, 0).is_empty());

        // A call whose result was cut away is dropped, not left dangling.
        let dangling: Vec<Value> = records[..2].to_vec();
        let kept = MinimaxCodeSessionWriter::trim_records(&dangling, 5);
        assert_eq!(kept.len(), 1, "the unanswered call's record is dropped");

        // trim_session_file counts only the timeline's conversation events.
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("messages.jsonl");
        std::fs::write(&path, FIXTURE).unwrap();
        let tl = timeline(vec![
            ObservedEventKind::UserMessage {
                content: "run".into(),
            },
            ObservedEventKind::FileModification {
                path: PathBuf::from("x"),
                modification_type: ah_core::observed_events::FileModificationType::Created,
                bytes_changed: 1,
            },
            ObservedEventKind::ToolExecution {
                tool_name: "bash".into(),
                args: json!({}),
                result: ToolResult::success(String::new()),
                duration_ms: 1,
            },
        ]);
        let trimmed = MinimaxCodeSessionWriter::new().trim_session_file(&path, 3, &tl).unwrap();
        assert_eq!(roles(&trimmed.bytes), ["user", "assistant", "toolResult"]);
    }
}
