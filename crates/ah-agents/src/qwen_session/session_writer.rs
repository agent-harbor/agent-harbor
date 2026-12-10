// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Qwen Code session writer implementation.
//!
//! See the [module docs][crate::qwen_session] for the on-disk format and the
//! STEP-0 empirical rationale for targeting the parentUuid-chained record log
//! (`~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl`) resumed via
//! `qwen -r <sessionId>` — qwen has diverged from gemini's `--session-file`
//! auto-session.

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionFileIdentity, SessionMetadata,
};
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::gemini_session::map_tool_name_to_gemini;
use crate::session_watchers::qwen::part_object_to_text;

/// MIME type for the JSONL session record.
const JSONL_MIME_TYPE: &str = "application/jsonl";

/// File extension for the Qwen native session store.
const FILE_EXTENSION: &str = "jsonl";

/// Default qwen version stamped into records when the timeline carries none.
const DEFAULT_QWEN_VERSION: &str = "0.19.9";

/// Get the user's home directory (falls back to /tmp).
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

/// Sanitize a project path the way qwen's `sanitizeCwd` does (identical to
/// claude-code's `encode_project_path`): replace every non-alphanumeric
/// character with `-`.
fn sanitize_cwd(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// A synthesized tool call within an assistant turn.
#[derive(Debug, Clone)]
struct ToolCallRec {
    id: String,
    name: String,
    args: serde_json::Value,
    result: String,
    is_error: bool,
}

/// One logical turn destined for one or more `MessageRecord` lines.
#[derive(Debug, Clone)]
struct QwenMessage {
    /// "user" or "assistant".
    role: &'static str,
    /// Concatenated text content.
    text: String,
    /// Tool calls attached to an `assistant` turn.
    tool_calls: Vec<ToolCallRec>,
}

/// Qwen session writer that synthesizes a resumable parentUuid-chained record
/// log from an observed event timeline.
///
/// # Example
///
/// ```rust
/// use ah_agents::qwen_session::QwenSessionWriter;
/// use ah_core::{AgentSessionWriter, AgentType};
///
/// let writer = QwenSessionWriter::new();
/// assert_eq!(writer.agent_type(), AgentType::Qwen);
/// assert_eq!(writer.file_extension(), "jsonl");
/// ```
#[derive(Debug, Clone, Default)]
pub struct QwenSessionWriter {}

impl QwenSessionWriter {
    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]): it skips thinking and
    /// the observed side effects that map to no message, and merges a turn's assistant text
    /// into one model message ahead of its tool calls.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::Thinking,
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
        WriterLoss::TextAfterToolResult,
    ];

    /// The error Qwen Code itself answers a dangling call with: on resume
    /// (`startChat`, after the transcript loads) its
    /// `repairOrphanedToolUseTurns` gives every `functionCall` that no
    /// `functionResponse` answers a synthetic
    /// `{"functionResponse":{"id","name","response":{"error":<this>}}}`
    /// (`ORPHAN_TOOL_USE_REPAIR_REASON`, `applyRepair`; qwen-code 0.23.4, the
    /// bundled `chunks/chunk-DCRVSIK6.js`; the TypeScript source is not
    /// checked out).
    pub const ORPHANED_CALL_ERROR: &'static str = "Tool execution result was not recorded \u{2014} \
         likely interrupted by network failure, abort, or process exit. Treat as failure and \
         retry if needed.";

    /// How this writer handles a dangling tool call (`ToolResult::no_result`).
    /// The registry declares no dangling-call behavior for Qwen Code
    /// (`NotApplicable`), and Qwen Code's own form of an unanswered call is
    /// established by its installed bundle, so the writer closes the call in
    /// that form: a `tool_result` record whose `functionResponse` carries
    /// [`Self::ORPHANED_CALL_ERROR`] as its `error`, the record a real tool
    /// error gets. It never writes a result the tool did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling =
        DanglingCallHandling::ClosedAsInterrupted {
            native_form: "a `functionResponse` whose error is Qwen Code's \
                      ORPHAN_TOOL_USE_REPAIR_REASON (qwen-code 0.23.4 \
                      repairOrphanedToolUseTurns)",
        };

    /// Create a new Qwen session writer.
    pub fn new() -> Self {
        Self {}
    }

    /// Resolve the qwen session id: prefer a caller-provided
    /// [`SessionMetadata::session_id`], otherwise generate one.
    fn resolve_session_id(session_metadata: &SessionMetadata) -> String {
        let candidate = session_metadata.session_id.trim();
        if candidate.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            candidate.to_string()
        }
    }

    /// Fold observed events into ordered qwen turns. Consecutive assistant text
    /// and tool executions are grouped into a single assistant turn (its text +
    /// `functionCall` parts, followed by one `tool_result` record per tool), and
    /// each user message is standalone — the turn shape a real qwen session
    /// records and resumes from.
    fn events_to_messages(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
    ) -> Vec<QwenMessage> {
        let mut messages: Vec<QwenMessage> = Vec::new();

        fn ensure_assistant(messages: &mut Vec<QwenMessage>) -> &mut QwenMessage {
            if !matches!(messages.last(), Some(m) if m.role == "assistant") {
                messages.push(QwenMessage {
                    role: "assistant",
                    text: String::new(),
                    tool_calls: Vec::new(),
                });
            }
            messages.last_mut().expect("assistant message just ensured")
        }

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::UserMessage { content } => {
                    messages.push(QwenMessage {
                        role: "user",
                        text: content.clone(),
                        tool_calls: Vec::new(),
                    });
                }
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    if *is_thinking {
                        continue;
                    }
                    let msg = ensure_assistant(&mut messages);
                    if !msg.text.is_empty() {
                        msg.text.push('\n');
                    }
                    msg.text.push_str(content);
                }
                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    // A dangling call is closed with Qwen Code's own repair
                    // error (`Self::DANGLING_TOOL_CALLS`).
                    let (result, is_error) = if result.is_no_result() {
                        (Self::ORPHANED_CALL_ERROR.to_string(), true)
                    } else {
                        (result.content.clone(), result.is_error)
                    };
                    let call = ToolCallRec {
                        id: tool_call_id(),
                        name: map_tool_name_to_gemini(tool_name),
                        args: args.clone(),
                        result,
                        is_error,
                    };
                    ensure_assistant(&mut messages).tool_calls.push(call);
                }
                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => continue,
            }
        }

        messages
    }

    /// Serialize ordered turns into the parentUuid-chained record-log JSONL bytes.
    fn build_jsonl(
        session_id: &str,
        cwd: &str,
        version: &str,
        started_at: DateTime<Utc>,
        messages: &[QwenMessage],
    ) -> AhResult<Vec<u8>> {
        let mut lines: Vec<String> = Vec::new();
        let mut prev_uuid: Option<String> = None;
        let mut clock = started_at;

        let mut push_record = |type_: &str, message: serde_json::Value, ts: &str| -> AhResult<()> {
            let uuid = Uuid::new_v4().to_string();
            let record = serde_json::json!({
                "uuid": uuid,
                "parentUuid": prev_uuid,
                "sessionId": session_id,
                "timestamp": ts,
                "type": type_,
                "cwd": cwd,
                "version": version,
                "message": message,
            });
            lines.push(
                serde_json::to_string(&record)
                    .map_err(|e| ah_core::Error::generic(format!("serialize qwen record: {e}")))?,
            );
            prev_uuid = Some(uuid);
            Ok(())
        };

        for message in messages {
            clock += chrono::Duration::seconds(1);
            let ts = clock.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

            if message.role == "user" {
                let msg = serde_json::json!({
                    "role": "user",
                    "parts": [{ "text": message.text }],
                });
                push_record("user", msg, &ts)?;
                continue;
            }

            // Assistant turn: one `assistant` record whose `parts[]` carry the
            // text (if any) followed by a `functionCall` part per tool, then one
            // `tool_result` record per tool with its `functionResponse`.
            let mut parts: Vec<serde_json::Value> = Vec::new();
            if !message.text.is_empty() {
                parts.push(serde_json::json!({ "text": message.text }));
            }
            for call in &message.tool_calls {
                parts.push(serde_json::json!({
                    "functionCall": {
                        "id": call.id,
                        "name": call.name,
                        "args": call.args,
                    }
                }));
            }
            if parts.is_empty() {
                // A degenerate empty assistant turn — skip so qwen does not see
                // an empty model message.
                continue;
            }
            let assistant_msg = serde_json::json!({ "role": "model", "parts": parts });
            push_record("assistant", assistant_msg, &ts)?;

            for call in &message.tool_calls {
                let response = if call.is_error {
                    serde_json::json!({ "error": call.result })
                } else {
                    serde_json::json!({ "output": call.result })
                };
                let tool_msg = serde_json::json!({
                    "role": "user",
                    "parts": [{
                        "functionResponse": {
                            "id": call.id,
                            "name": call.name,
                            "response": response,
                        }
                    }],
                });
                push_record("tool_result", tool_msg, &ts)?;
            }
        }

        let mut out = lines.join("\n");
        out.push('\n');
        Ok(out.into_bytes())
    }

    /// Parse a parentUuid-chained record log back into `(session_id, cwd,
    /// version, messages)`. Used by [`Self::trim_session_file`] and
    /// [`Self::inject_message`]. `system` records are skipped; `tool_result`
    /// records fold their `functionResponse` back onto the preceding assistant
    /// turn's matching `functionCall`.
    #[allow(clippy::type_complexity)]
    /// Rebuild `session_content` with the user turn `message` appended. Its
    /// records name `session` when it is given (a blank field of it falls
    /// back to what the content names), else the session ID and cwd the
    /// content's records name.
    fn append_user_turn(
        session_content: &mut SessionFileContent,
        message: &str,
        session: Option<SessionFileIdentity<'_>>,
    ) -> AhResult<()> {
        let (recorded_id, recorded_cwd, version, mut messages) =
            Self::read_jsonl(&session_content.bytes)?;
        let session_id = session
            .map(|session| session.session_id.trim())
            .filter(|id| !id.is_empty())
            .map_or(recorded_id, str::to_string);
        let cwd = session
            .map(|session| session.cwd.to_string_lossy().into_owned())
            .filter(|cwd| !cwd.is_empty())
            .unwrap_or(recorded_cwd);
        messages.push(QwenMessage {
            role: "user",
            text: message.to_string(),
            tool_calls: Vec::new(),
        });
        let out = Self::build_jsonl(&session_id, &cwd, &version, Utc::now(), &messages)?;
        session_content.bytes = out;
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
        Ok(())
    }

    fn read_jsonl(bytes: &[u8]) -> AhResult<(String, String, String, Vec<QwenMessage>)> {
        let text = String::from_utf8_lossy(bytes);
        let mut session_id = String::new();
        let mut cwd = String::new();
        let mut version = DEFAULT_QWEN_VERSION.to_string();
        let mut messages: Vec<QwenMessage> = Vec::new();

        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let value: serde_json::Value = serde_json::from_str(line)
                .map_err(|e| ah_core::Error::generic(format!("parse qwen record: {e}")))?;
            if session_id.is_empty() {
                if let Some(s) = value.get("sessionId").and_then(|v| v.as_str()) {
                    session_id = s.to_string();
                }
            }
            if cwd.is_empty() {
                if let Some(s) = value.get("cwd").and_then(|v| v.as_str()) {
                    cwd = s.to_string();
                }
            }
            if let Some(v) = value.get("version").and_then(|v| v.as_str()) {
                version = v.to_string();
            }

            let type_ = value.get("type").and_then(|t| t.as_str()).unwrap_or_default();
            let parts =
                value.get("message").and_then(|m| m.get("parts")).and_then(|p| p.as_array());

            match type_ {
                "user" => {
                    let text = parts
                        .map(|parts| {
                            parts.iter().map(part_object_to_text).collect::<Vec<_>>().join("")
                        })
                        .unwrap_or_default();
                    if !text.is_empty() {
                        messages.push(QwenMessage {
                            role: "user",
                            text,
                            tool_calls: Vec::new(),
                        });
                    }
                }
                "assistant" => {
                    let mut text = String::new();
                    let mut tool_calls = Vec::new();
                    if let Some(parts) = parts {
                        for part in parts {
                            if let Some(fc) = part.get("functionCall") {
                                tool_calls.push(ToolCallRec {
                                    id: fc
                                        .get("id")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default()
                                        .to_string(),
                                    name: fc
                                        .get("name")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default()
                                        .to_string(),
                                    args: fc
                                        .get("args")
                                        .cloned()
                                        .unwrap_or_else(|| serde_json::json!({})),
                                    result: String::new(),
                                    is_error: false,
                                });
                            } else {
                                let t = part_object_to_text(part);
                                if !t.is_empty() {
                                    text.push_str(&t);
                                }
                            }
                        }
                    }
                    messages.push(QwenMessage {
                        role: "assistant",
                        text,
                        tool_calls,
                    });
                }
                "tool_result" => {
                    if let Some(parts) = parts {
                        for part in parts {
                            let Some(fr) = part.get("functionResponse") else {
                                continue;
                            };
                            let id = fr.get("id").and_then(|v| v.as_str()).unwrap_or_default();
                            let response = fr.get("response");
                            let (result, is_error) = match response {
                                Some(r) if r.get("error").is_some() => (
                                    r.get("error")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or_default()
                                        .to_string(),
                                    true,
                                ),
                                Some(r) => (
                                    r.get("output")
                                        .and_then(|v| v.as_str())
                                        .map(|s| s.to_string())
                                        .unwrap_or_else(|| r.to_string()),
                                    false,
                                ),
                                None => (String::new(), false),
                            };
                            // Fold onto the matching functionCall in the last
                            // assistant turn.
                            if let Some(assistant) =
                                messages.iter_mut().rev().find(|m| m.role == "assistant")
                            {
                                if let Some(call) =
                                    assistant.tool_calls.iter_mut().find(|c| c.id == id)
                                {
                                    call.result = result;
                                    call.is_error = is_error;
                                }
                            }
                        }
                    }
                }
                // "system" and any unknown types are non-conversational.
                _ => {}
            }
        }

        Ok((session_id, cwd, version, messages))
    }
}

/// Generate a qwen-style tool `callID`.
fn tool_call_id() -> String {
    let hex = Uuid::new_v4().as_simple().to_string();
    format!("call_{}", &hex[..12])
}

impl AgentSessionWriter for QwenSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Qwen
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {} is out of bounds (timeline has {} events)",
                up_to_event_index,
                timeline.len()
            )));
        }

        let session_id = Self::resolve_session_id(session_metadata);
        let cwd = session_metadata.cwd.to_string_lossy().to_string();
        let version = session_metadata
            .agent_version
            .clone()
            .unwrap_or_else(|| DEFAULT_QWEN_VERSION.to_string());
        let messages = self.events_to_messages(timeline, up_to_event_index);
        let bytes = Self::build_jsonl(
            &session_id,
            &cwd,
            &version,
            session_metadata.started_at,
            &messages,
        )?;
        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSONL_MIME_TYPE,
        ))
    }

    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        _timeline: &ObservedEventTimeline,
    ) -> AhResult<SessionFileContent> {
        let bytes = std::fs::read(original_path).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to read session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;
        let (session_id, cwd, version, messages) = Self::read_jsonl(&bytes)?;
        let keep = std::cmp::min(up_to_event_index, messages.len());
        let trimmed = &messages[..keep];
        let out = Self::build_jsonl(&session_id, &cwd, &version, Utc::now(), trimmed)?;
        Ok(SessionFileContent::with_auto_checksum(out, JSONL_MIME_TYPE))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        Self::append_user_turn(session_content, message, None)
    }

    /// Every record names the session and its cwd, so the rebuilt file names
    /// `session`, the fork the forker allocated, even when the content has no
    /// record yet to read them from (a fork at the first event), where
    /// [`Self::inject_message`] could only write them empty.
    fn inject_message_for(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
        session: SessionFileIdentity<'_>,
    ) -> AhResult<()> {
        Self::append_user_turn(session_content, message, Some(session))
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, project_path: &Path) -> PathBuf {
        // Qwen keeps its session at
        // `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl`; the
        // per-project dir is derived from the workspace path (claude-code style).
        // The resume harness instead resumes via `qwen -r <sessionId>` after
        // placing the synthesized `<sessionId>.jsonl` in this project chats dir.
        dirs_home()
            .join(".qwen")
            .join("projects")
            .join(sanitize_cwd(project_path))
            .join("chats")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ObservedEventKind, ToolResult as AhToolResult};
    use std::path::PathBuf;

    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "d9ba2ef0-c85a-42c5-a352-9b5f15ac946c".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_model("qwen-max")
        .with_provider("openai");
        let mut timeline = ObservedEventTimeline::new(AgentType::Qwen, metadata);

        timeline.push_event(ObservedEvent::new(
            "e0".to_string(),
            ObservedEventKind::UserMessage {
                content: "List files and read main".to_string(),
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "e1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll help you with that task.".to_string(),
                is_thinking: false,
            },
            50,
        ));
        timeline.push_event(ObservedEvent::new(
            "e2".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({ "command": "ls -la" }),
                result: AhToolResult::success("file1.txt\nfile2.txt"),
                duration_ms: 15,
            },
            100,
        ));
        timeline.push_event(ObservedEvent::new(
            "e3".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({ "absolute_path": "/home/user/project/src/main.rs" }),
                result: AhToolResult::success("fn main() {}"),
                duration_ms: 10,
            },
            200,
        ));

        timeline
    }

    fn parse_lines(bytes: &[u8]) -> Vec<serde_json::Value> {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("valid json line"))
            .collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type_and_extension() {
        let w = QwenSessionWriter::new();
        assert_eq!(w.agent_type(), AgentType::Qwen);
        assert_eq!(w.file_extension(), "jsonl");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_storage_pattern_project_layout() {
        let w = QwenSessionWriter::new();
        let path = w.storage_pattern(Path::new("/home/user/project"));
        // Normalize separators: `storage_pattern` returns an OS-native path, so
        // the layout uses `\` on Windows. The assertion is about the structure
        // (`.qwen/projects/<slug>/chats`), not the host separator.
        let s = path.to_string_lossy().replace('\\', "/");
        assert!(
            s.contains(".qwen/projects/-home-user-project/chats"),
            "path: {s}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generated_record_shapes() {
        let w = QwenSessionWriter::new();
        let timeline = create_test_timeline();
        let content = w
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(content.mime_type, JSONL_MIME_TYPE);
        assert!(content.verify_checksum());

        let lines = parse_lines(&content.bytes);
        // user + assistant(text+2 functionCalls) + 2 tool_result = 4 records
        assert_eq!(lines.len(), 4, "lines: {lines:#?}");

        assert_eq!(lines[0]["type"], "user");
        assert_eq!(lines[0]["message"]["role"], "user");
        assert_eq!(
            lines[0]["message"]["parts"][0]["text"],
            "List files and read main"
        );
        assert!(lines[0]["parentUuid"].is_null());

        assert_eq!(lines[1]["type"], "assistant");
        assert_eq!(lines[1]["message"]["role"], "model");
        assert_eq!(
            lines[1]["message"]["parts"][0]["text"],
            "I'll help you with that task."
        );
        assert_eq!(
            lines[1]["message"]["parts"][1]["functionCall"]["name"],
            "run_shell_command"
        );
        assert_eq!(
            lines[1]["message"]["parts"][1]["functionCall"]["args"]["command"],
            "ls -la"
        );
        assert_eq!(
            lines[1]["message"]["parts"][2]["functionCall"]["name"],
            "read_file"
        );

        assert_eq!(lines[2]["type"], "tool_result");
        assert_eq!(
            lines[2]["message"]["parts"][0]["functionResponse"]["response"]["output"],
            "file1.txt\nfile2.txt"
        );
        assert_eq!(lines[3]["type"], "tool_result");

        // parentUuid chain is linear.
        assert_eq!(lines[1]["parentUuid"], lines[0]["uuid"]);
        assert_eq!(lines[2]["parentUuid"], lines[1]["uuid"]);
        assert_eq!(lines[3]["parentUuid"], lines[2]["uuid"]);

        // session id preserved from metadata.
        assert_eq!(
            lines[0]["sessionId"],
            "d9ba2ef0-c85a-42c5-a352-9b5f15ac946c"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_error_tool_status() {
        let metadata = SessionMetadata::new("s".to_string(), PathBuf::from("/ws"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Qwen, metadata);
        timeline.push_event(ObservedEvent::new(
            "e0".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({ "command": "cat /nope" }),
                result: AhToolResult::error("No such file"),
                duration_ms: 1,
            },
            0,
        ));
        let content = QwenSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let lines = parse_lines(&content.bytes);
        assert_eq!(lines[1]["type"], "tool_result");
        assert_eq!(
            lines[1]["message"]["parts"][0]["functionResponse"]["response"]["error"],
            "No such file"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_thinking_skipped() {
        let metadata = SessionMetadata::new("s".to_string(), PathBuf::from("/ws"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Qwen, metadata);
        timeline.push_event(ObservedEvent::new(
            "e0".to_string(),
            ObservedEventKind::AgentMessage {
                content: "thinking...".to_string(),
                is_thinking: true,
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "e1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "the answer".to_string(),
                is_thinking: false,
            },
            1,
        ));
        let content = QwenSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let lines = parse_lines(&content.bytes);
        assert_eq!(lines.len(), 1); // one assistant record
        assert_eq!(lines[0]["message"]["parts"][0]["text"], "the answer");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_out_of_bounds() {
        let w = QwenSessionWriter::new();
        let timeline = create_test_timeline();
        assert!(
            w.generate_session_file(&timeline, 100, &timeline.session)
                .unwrap_err()
                .to_string()
                .contains("out of bounds")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_and_inject() {
        let w = QwenSessionWriter::new();
        let timeline = create_test_timeline();
        let full = w
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("session-1.jsonl");
        std::fs::write(&path, &full.bytes).unwrap();

        // Keep only the first message (the user turn).
        let trimmed = w.trim_session_file(&path, 1, &timeline).expect("trim");
        let lines = parse_lines(&trimmed.bytes);
        assert_eq!(lines.len(), 1); // user only
        assert_eq!(lines[0]["type"], "user");

        // Inject appends a user turn.
        let mut content = full;
        let before = parse_lines(&content.bytes).len();
        w.inject_message(&mut content, "Please continue.").expect("inject");
        let after = parse_lines(&content.bytes);
        assert_eq!(after.len(), before + 1);
        assert_eq!(after.last().unwrap()["type"], "user");
        assert_eq!(
            after.last().unwrap()["message"]["parts"][0]["text"],
            "Please continue."
        );
        assert!(content.verify_checksum());
    }

    /// Write -> read via the production Qwen read watcher yields the same
    /// observed events (write->read identity).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_write_read_round_trip_via_watcher() {
        use crate::session_watchers::{QwenSessionWatcher, SessionEntryType, SessionFileWatcher};
        use tokio::time::{Duration, timeout};

        let w = QwenSessionWriter::new();
        let timeline = create_test_timeline();
        let content = w
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");

        let temp = tempfile::tempdir().unwrap();
        let sid = "d9ba2ef0-c85a-42c5-a352-9b5f15ac946c";
        let path = temp.path().join(format!("{sid}.jsonl"));
        std::fs::write(&path, &content.bytes).unwrap();

        let mut watcher = QwenSessionWatcher::new(path.clone());
        let mut rx = watcher.start(false).await.expect("start watcher");

        let mut entries = Vec::new();
        // user + agent + tooluse + toolresult + tooluse + toolresult = 6
        for _ in 0..6 {
            match timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ev)) => entries.push(ev.entry_type),
                _ => break,
            }
        }
        watcher.stop().await.expect("stop");

        // Qwen groups both `functionCall` parts in one assistant record, then
        // emits one `tool_result` record per tool — so the read-back order is
        // User, Agent, ToolUse, ToolUse, ToolResult, ToolResult (NOT gemini's
        // interleaved ToolUse/ToolResult).
        assert_eq!(entries.len(), 6, "entries: {entries:#?}");
        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "List files and read main")
        );
        assert!(matches!(&entries[1], SessionEntryType::AgentMessage { .. }));
        assert!(matches!(
            &entries[2],
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "run_shell_command"
        ));
        assert!(matches!(
            &entries[3],
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "read_file"
        ));
        assert!(matches!(&entries[4], SessionEntryType::ToolResult { is_error, .. } if !*is_error));
        assert!(matches!(&entries[5], SessionEntryType::ToolResult { .. }));
    }

    /// Every record names the session and its cwd, and an empty session (a
    /// fork at the first event) has no record to read them from: a turn
    /// injected for a session names it (`inject_message_for`), where a plain
    /// injection could only write them empty.
    #[test]
    #[serial_test::parallel(env)]
    fn an_injected_turn_names_the_session_it_is_injected_for() {
        let w = QwenSessionWriter::new();
        let timeline = create_test_timeline();
        let fork_id = "8b2f4d6a-1c3e-4a5b-9c7d-2e4f6a8b0c1d";
        let session = SessionFileIdentity::new(fork_id, Path::new("/srv/fork-workspace"));

        let mut content = w.generate_session_file(&timeline, 0, &timeline.session).expect("empty");
        w.inject_message_for(&mut content, "hi", session).expect("inject");
        let records = parse_lines(&content.bytes);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["type"], "user");
        assert_eq!(records[0]["sessionId"], fork_id);
        assert_eq!(records[0]["cwd"], "/srv/fork-workspace");
        assert!(content.verify_checksum());

        let mut content = w
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        w.inject_message_for(&mut content, "Please continue.", session).expect("inject");
        let records = parse_lines(&content.bytes);
        assert_eq!(records.last().unwrap()["type"], "user");
        for record in &records {
            assert_eq!(record["sessionId"], fork_id, "{record}");
            assert_eq!(record["cwd"], "/srv/fork-workspace", "{record}");
        }
    }
}
