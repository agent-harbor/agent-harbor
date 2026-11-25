// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code session writer and fork helper (MiniMax Code campaign M10).
//!
//! [`MinimaxCodeSessionWriter`] produces a session's `messages.jsonl`: from an
//! observed timeline ([`AgentSessionWriter::generate_session_file`]), or by
//! trimming a recorded file at an event boundary
//! ([`AgentSessionWriter::trim_session_file`]). [`fork_session`] stores such
//! a file as a **new** MiniMax Code session that `mcode --session <id>`
//! resumes. The format is in `docs/research/MiniMax-Code-Session-File-Format.md`.
//!
//! # What resuming needs (measured against 0.7.6)
//!
//! - `messages.jsonl` is the model-facing history: a trimmed file is what the
//!   resumed turn sends, whatever `runtime-state.sqlite` still lists. Trimming
//!   in place (same session id) therefore works on its own.
//! - A session under a **new** id is found only through its
//!   `local_runtime_sessions` row, whose `history_relative_dir` names the
//!   session directory ("Session not found" otherwise), and is read from its
//!   file only when `local_runtime_pi_history_file_migrations` records the
//!   history as materialized (else `mcode` tries to rebuild it from legacy
//!   sources and refuses: "Canonical history materialization is ambiguous").
//!
//! [`fork_session`] writes exactly those: the dated session directory with a
//! `manifest.json` and the history, and the two rows, in one transaction.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use base64::Engine as _;
use serde_json::{Value, json};

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};

const JSONL_MIME_TYPE: &str = "application/x-jsonlines";
/// The runtime database, relative to the data directory.
pub const RUNTIME_STATE_DB: &str = "v2/sqlite/runtime-state.sqlite";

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

    /// A staging path in the data directory. A fork MiniMax Code can resume
    /// is stored by [`fork_session`], which picks the dated session
    /// directory and registers the session.
    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        Self::data_dir()
            .join("v2")
            .join("sessions")
            .join("forked")
            .join("messages.jsonl")
    }
}

/// A session [`fork_session`] created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkedSession {
    /// The new `mvs_<hex>` id, for `mcode --session <id>`.
    pub session_id: String,
    /// Its session directory.
    pub dir: PathBuf,
}

/// The dated directory name of a session created at `created_ms` (UTC).
fn session_dir_relative(session_id: &str, created_ms: i64) -> anyhow::Result<String> {
    let at = chrono::DateTime::from_timestamp_millis(created_ms)
        .ok_or_else(|| anyhow::anyhow!("invalid creation time {created_ms}"))?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(session_id);
    Ok(format!(
        "{}-session_{encoded}",
        at.format("%Y/%m/%d/%H-%M-%S-%3f")
    ))
}

/// Store `messages` (a `messages.jsonl`, as the writer produces it) as a new
/// MiniMax Code session in `data_dir`, cloned from the metadata of
/// `source_session_id` (its agent, workspace and settings), and register it
/// so `mcode --session <id>` resumes it (see the module docs).
///
/// Every record gets a fresh `message_id`, and every turn a fresh `turn_id`,
/// so nothing the source session's rows name is reused. Run it only while no
/// `mcode` uses the data directory; the database is opened through
/// [`ah_foreign_sqlite::open_foreign_sqlite_read_write`] (hardened, honours
/// the WAL, waits out a lock) and both rows are written in one transaction
/// after the files are in place.
pub fn fork_session(
    data_dir: &Path,
    source_session_id: &str,
    messages: &[u8],
) -> anyhow::Result<ForkedSession> {
    let records = MinimaxCodeSessionWriter::parse_jsonl(messages)?;
    let session_id = format!("mvs_{}", hex_id());
    let created = now_ms();
    let relative = session_dir_relative(&session_id, created)?;
    let dir = data_dir.join("v2").join("sessions").join(&relative);

    let mut conn = ah_foreign_sqlite::open_foreign_sqlite_read_write(
        &data_dir.join(RUNTIME_STATE_DB),
        ah_foreign_sqlite::ForeignWriteOptions {
            busy_timeout: Some(std::time::Duration::from_secs(10)),
        },
    )?;
    let columns: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT name FROM pragma_table_info('local_runtime_sessions')")?;
        let names = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<String>, _>>()?;
        names
    };
    for required in [
        "session_id",
        "record_json",
        "history_relative_dir",
        "created_at_ms",
        "updated_at_ms",
    ] {
        if !columns.iter().any(|c| c == required) {
            anyhow::bail!(
                "local_runtime_sessions has no {required} column (unsupported MiniMax Code version)"
            );
        }
    }
    let column_list = columns.join(", ");
    let mut source: Vec<rusqlite::types::Value> = conn
        .query_row(
            &format!("SELECT {column_list} FROM local_runtime_sessions WHERE session_id = ?1"),
            [source_session_id],
            |row| (0..columns.len()).map(|i| row.get::<_, rusqlite::types::Value>(i)).collect(),
        )
        .map_err(|e| {
            anyhow::anyhow!("source session {source_session_id} is not registered: {e}")
        })?;
    let marker: (i64, String, i64, String) = conn
        .query_row(
            "SELECT migrated_at_ms, source, message_count, target_revision \
             FROM local_runtime_pi_history_file_migrations WHERE session_id = ?1",
            [source_session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|e| {
            anyhow::anyhow!("source session {source_session_id} has no history marker: {e}")
        })?;

    // The files first: the rows make the session visible.
    let mut turn_ids = std::collections::HashMap::new();
    let mut lines = Vec::with_capacity(messages.len());
    for mut record in records {
        let role = record["message"]["role"].as_str().unwrap_or_default().to_string();
        record["message_id"] = Value::String(if role == "user" {
            format!("msg-user-v1-{}", hex_id())
        } else {
            format!("msg-{}", hex_id())
        });
        let old = record["turn_id"].as_str().unwrap_or_default().to_string();
        let new_turn = turn_ids
            .entry(old)
            .or_insert_with(|| format!("turn_ah_{}", &hex_id()[..12]))
            .clone();
        record["turn_id"] = Value::String(new_turn);
        lines.extend_from_slice(serde_json::to_string(&record)?.as_bytes());
        lines.push(b'\n');
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("messages.jsonl"), &lines)?;
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let manifest = json!({
        "schemaVersion": 1,
        "sessionId": session_id,
        "createdAtMs": created,
        "updatedAtMs": created,
        "source": "local-runtime",
        "layout": "v2-final-dated-session",
        "paths": {
            "sessionDir": dir.to_string_lossy(),
            "ledger": path("ledger.jsonl"),
            "display": path("display.jsonl"),
            "snapshot": path("snapshot.json"),
            "reports": path("reports"),
            "messages": path("messages.jsonl"),
        }
    });
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;

    let set =
        |values: &mut Vec<rusqlite::types::Value>, name: &str, value: rusqlite::types::Value| {
            if let Some(i) = columns.iter().position(|c| c == name) {
                values[i] = value;
            }
        };
    let record_index = columns.iter().position(|c| c == "record_json").expect("checked above");
    let mut record_json: Value = match &source[record_index] {
        rusqlite::types::Value::Text(text) => serde_json::from_str(text)?,
        _ => anyhow::bail!("source session record_json is not text"),
    };
    record_json["sessionId"] = Value::String(session_id.clone());
    record_json["createdAtMs"] = json!(created);
    record_json["updatedAtMs"] = json!(created);
    set(&mut source, "session_id", session_id.clone().into());
    set(
        &mut source,
        "record_json",
        serde_json::to_string(&record_json)?.into(),
    );
    set(&mut source, "history_relative_dir", relative.clone().into());
    set(&mut source, "created_at_ms", created.into());
    set(&mut source, "updated_at_ms", created.into());
    set(
        &mut source,
        "parent_session_id",
        rusqlite::types::Value::Null,
    );

    let tx = conn.transaction()?;
    let placeholders = (1..=columns.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
    tx.execute(
        &format!("INSERT INTO local_runtime_sessions ({column_list}) VALUES ({placeholders})"),
        rusqlite::params_from_iter(source.iter()),
    )?;
    tx.execute(
        "INSERT INTO local_runtime_pi_history_file_migrations \
         (session_id, migrated_at_ms, source, message_count, target_revision) VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![session_id, marker.0, marker.1, marker.2, marker.3],
    )?;
    tx.commit()?;
    Ok(ForkedSession { session_id, dir })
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

    /// Run one headless turn of the real binary in `home` (optionally in
    /// `session`), retrying the upstream teardown abort; the turn's output.
    async fn real_turn(
        agent: &crate::minimax_code::MinimaxCodeAgent,
        home: &Path,
        work: &Path,
        url: &str,
        prompt: &str,
        session: Option<&str>,
    ) -> std::process::Output {
        use crate::minimax_code::{MinimaxCodeLaunchMode, tests as adapter};
        for attempt in 1..=6 {
            let config =
                adapter::base_config(home, work).prompt(prompt).api_server(url.to_string());
            let mode = MinimaxCodeLaunchMode::Exec {
                session: session.map(str::to_string),
            };
            let mut cmd = agent.prepare_launch_mode(config, mode).await.expect("prepare");
            cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
            let output = tokio::time::timeout(std::time::Duration::from_secs(180), cmd.output())
                .await
                .expect("mcode finishes within 180 s")
                .expect("spawn mcode");
            if adapter::is_upstream_teardown_abort(&output) && attempt < 6 {
                continue;
            }
            return output;
        }
        unreachable!()
    }

    fn session_of(output: &std::process::Output) -> String {
        let text = String::from_utf8_lossy(&output.stdout);
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find_map(|v| v["sessionId"].as_str().map(str::to_string))
            .unwrap_or_else(|| panic!("no session id in {text}"))
    }

    /// M10 verification: a session trimmed by the writer and forked under a
    /// new id resumes in the real `mcode` at the trimmed point — the resumed
    /// turn sends the model the kept turn and the new prompt, and nothing of
    /// the turn that was cut. A host without the binary records a tracked
    /// skip.
    #[tokio::test]
    async fn test_minimax_code_forked_session_resumes_at_the_trimmed_point() {
        use crate::minimax_code::tests as adapter;
        let Some(binary) = adapter::mcode_binary() else {
            ci_skip_tracker::skip_void!(
                "`mcode` (MiniMax Code) is not on PATH and AH_MCODE_BINARY is unset"
            );
        };
        let agent = crate::minimax_code::MinimaxCodeAgent::with_binary(binary.to_string_lossy());
        let responder = adapter::AnthropicResponder::start();
        let home = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let first = real_turn(
            &agent,
            home.path(),
            work.path(),
            &responder.url,
            "first ALPHA",
            None,
        )
        .await;
        assert!(first.status.success(), "first turn: {:?}", first.status);
        let source = session_of(&first);
        let second = real_turn(
            &agent,
            home.path(),
            work.path(),
            &responder.url,
            "second BETA",
            Some(&source),
        )
        .await;
        assert!(second.status.success(), "second turn: {:?}", second.status);

        let data_dir = home.path().join(".minimax");
        let log = std::fs::read_dir(data_dir.join("v2/sessions"))
            .unwrap()
            .flatten()
            .flat_map(|y| std::fs::read_dir(y.path()).into_iter().flatten().flatten())
            .flat_map(|m| std::fs::read_dir(m.path()).into_iter().flatten().flatten())
            .flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
            .map(|s| s.path().join("messages.jsonl"))
            .find(|p| p.is_file())
            .expect("the source session's history");
        let records = MinimaxCodeSessionWriter::parse_jsonl(&std::fs::read(&log).unwrap()).unwrap();
        // Keep turn 1: its prompt and its reply.
        let kept = MinimaxCodeSessionWriter::trim_records(&records, 2);
        let bytes = MinimaxCodeSessionWriter::records_to_bytes(&kept).unwrap();
        let fork = fork_session(&data_dir, &source, &bytes).expect("fork");
        assert_ne!(fork.session_id, source);

        let before = responder.requests.lock().unwrap().len();
        let third = real_turn(
            &agent,
            home.path(),
            work.path(),
            &responder.url,
            "third GAMMA",
            Some(&fork.session_id),
        )
        .await;
        assert!(
            third.status.success(),
            "the fork resumes: {:?} {}",
            third.status,
            String::from_utf8_lossy(&third.stdout)
        );
        let requests = responder.requests.lock().unwrap().clone();
        let (_, body) = requests[before..]
            .iter()
            .rev()
            .find(|(path, _)| path == "/v1/messages")
            .expect("the fork's turn reached the model");
        let body: Value = serde_json::from_str(body).unwrap();
        let text = body["messages"].to_string();
        assert!(text.contains("ALPHA"), "the kept turn is in the history");
        assert!(text.contains("GAMMA"), "the new prompt is sent");
        assert!(!text.contains("BETA"), "the trimmed turn is gone");
    }

    #[test]
    fn minimax_code_session_dir_names_round_trip() {
        let relative =
            session_dir_relative("mvs_e67cdbdb085f4ebf9ad4be27eb0cee13", 1795542344684).unwrap();
        assert_eq!(
            relative,
            "2026/11/24/17-45-44-684-session_bXZzX2U2N2NkYmRiMDg1ZjRlYmY5YWQ0YmUyN2ViMGNlZTEz"
        );
        let name = relative.rsplit('/').next().unwrap();
        assert_eq!(
            crate::session_watchers::minimax_code::session_id_from_dir_name(name).as_deref(),
            Some("mvs_e67cdbdb085f4ebf9ad4be27eb0cee13")
        );
    }
}
