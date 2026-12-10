// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gemini CLI session writer implementation.
//!
//! See the [module docs][crate::gemini_session] for the on-disk format and the
//! STEP-0 empirical rationale for targeting the auto-session `session-*.jsonl`
//! (`ConversationRecord`) rather than the interactive-only named checkpoint.

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionFileIdentity, SessionMetadata,
};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// MIME type for the JSONL session record.
const JSONL_MIME_TYPE: &str = "application/jsonl";

/// File extension for the Gemini native auto-session store.
const FILE_EXTENSION: &str = "jsonl";

/// Map an Agent Harbor tool name to the Gemini CLI native tool name.
///
/// Gemini's built-in tools are snake_case (`run_shell_command`, `read_file`,
/// `write_file`, `replace`, `search_file_content`, `glob`, `list_directory`, …).
pub fn map_tool_name_to_gemini(tool_name: &str) -> String {
    match tool_name {
        "Bash" | "bash" | "runCmd" | "run_shell_command" | "shell" => {
            "run_shell_command".to_string()
        }
        "Read" | "read" | "readFile" | "read_file" => "read_file".to_string(),
        "Write" | "write" | "writeFile" | "write_file" => "write_file".to_string(),
        "Edit" | "edit" | "editFile" | "replace" => "replace".to_string(),
        "Grep" | "grep" | "search_file_content" => "search_file_content".to_string(),
        "Glob" | "glob" => "glob".to_string(),
        "listDir" | "list" | "ls" | "list_directory" => "list_directory".to_string(),
        other => other.to_string(),
    }
}

/// Get the user's home directory (falls back to /tmp).
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

/// Generate a gemini-style message id.
fn message_id() -> String {
    format!("msg_{}", Uuid::new_v4().as_simple())
}

/// Generate a gemini-style tool `callID`.
fn tool_call_id() -> String {
    let hex = Uuid::new_v4().as_simple().to_string();
    format!("call_{}", &hex[..12])
}

/// A synthesized tool call within a gemini message.
#[derive(Debug, Clone)]
struct ToolCallRec {
    id: String,
    name: String,
    args: serde_json::Value,
    result: String,
    is_error: bool,
    /// A dangling call, closed as Gemini CLI records a cancelled one
    /// ([`GeminiSessionWriter::DANGLING_TOOL_CALLS`]).
    cancelled: bool,
}

/// One message destined for a `MessageRecord` line.
#[derive(Debug, Clone)]
struct GemMessage {
    /// "user" or "gemini".
    role: &'static str,
    /// Concatenated text content.
    text: String,
    /// Tool calls attached to a `gemini` turn.
    tool_calls: Vec<ToolCallRec>,
}

/// Gemini session writer that synthesizes a resumable auto-session
/// (`ConversationRecord`) JSONL from an observed event timeline.
///
/// # Example
///
/// ```rust
/// use ah_agents::gemini_session::GeminiSessionWriter;
/// use ah_core::{AgentSessionWriter, AgentType};
///
/// let writer = GeminiSessionWriter::new();
/// assert_eq!(writer.agent_type(), AgentType::Gemini);
/// assert_eq!(writer.file_extension(), "jsonl");
/// ```
#[derive(Debug, Clone, Default)]
pub struct GeminiSessionWriter {}

impl GeminiSessionWriter {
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

    /// The error Gemini CLI records for a tool call its execution was
    /// cancelled in, when the cancellation is an abort: `createCancelledResult`
    /// gives the call the status `cancelled` and the result
    /// `[{"functionResponse":{"id","name","response":{"error":<this>}}}]`
    /// (gemini-cli 0.40.1, the bundled `ToolExecutor.createCancelledResult`;
    /// `third-party/gemini-cli/packages/core/src/scheduler/tool-executor.ts`).
    /// On resume, `convertSessionToClientHistory` sends that result as the
    /// call's `functionResponse`.
    pub const CANCELLED_CALL_ERROR: &'static str = "[Operation Cancelled] Operation cancelled.";

    /// How this writer handles a dangling tool call (`ToolResult::no_result`).
    /// The registry declares no dangling-call behavior for Gemini CLI
    /// (`NotApplicable`), and Gemini CLI's own form of an interrupted call is
    /// established by its source, so the writer closes the call in that form:
    /// status `cancelled` with [`Self::CANCELLED_CALL_ERROR`]. It never writes
    /// a result the tool did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling =
        DanglingCallHandling::ClosedAsInterrupted {
            native_form: "a `cancelled` tool call whose functionResponse error is \"[Operation \
                      Cancelled] Operation cancelled.\" (gemini-cli 0.40.1 \
                      ToolExecutor.createCancelledResult)",
        };

    /// Create a new Gemini session writer.
    pub fn new() -> Self {
        Self {}
    }

    /// Resolve the gemini session id: prefer a caller-provided
    /// [`SessionMetadata::session_id`], otherwise generate one.
    fn resolve_session_id(session_metadata: &SessionMetadata) -> String {
        let candidate = session_metadata.session_id.trim();
        if candidate.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            candidate.to_string()
        }
    }

    /// Compute Gemini CLI's native metadata `projectHash`: lowercase-hex SHA-256
    /// over the exact, REAL-CASED project-root string.
    ///
    /// This mirrors gemini's `ChatRecordingService` constructor, which does
    /// `getProjectHash(config.getProjectRoot())` where `getProjectHash(p)` is
    /// `sha256(p)` and `getProjectRoot()` returns `path.resolve(targetDir)` with
    /// no case folding at all — verified against the bundled `@google/gemini-cli`
    /// 0.50.0 sources.
    ///
    /// Do NOT "fix" this to use
    /// [`ah_core::agent_paths::gemini_project_key`]. That is the OTHER of gemini's
    /// two project identities: the `projects.json` registry key and the
    /// `.project_root` ownership markers, which ARE case-folded on Windows. The
    /// two spellings must not be conflated — swapping them breaks resume in
    /// exactly the way each was written to prevent.
    fn project_hash(cwd: &str) -> String {
        format!("{:x}", Sha256::digest(cwd.as_bytes()))
    }

    /// Fold observed events into ordered gemini messages. Consecutive assistant
    /// text and tool executions are grouped into a single `gemini` message (its
    /// `content` text + `toolCalls[]`), and each user message is standalone —
    /// the turn shape a real gemini session records and resumes from.
    fn events_to_messages(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
    ) -> Vec<GemMessage> {
        let mut messages: Vec<GemMessage> = Vec::new();

        fn ensure_gemini(messages: &mut Vec<GemMessage>) -> &mut GemMessage {
            if !matches!(messages.last(), Some(m) if m.role == "gemini") {
                messages.push(GemMessage {
                    role: "gemini",
                    text: String::new(),
                    tool_calls: Vec::new(),
                });
            }
            messages.last_mut().expect("gemini message just ensured")
        }

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::UserMessage { content } => {
                    messages.push(GemMessage {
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
                    let msg = ensure_gemini(&mut messages);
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
                    let call = ToolCallRec {
                        id: tool_call_id(),
                        name: map_tool_name_to_gemini(tool_name),
                        args: args.clone(),
                        result: result.content.clone(),
                        is_error: result.is_error,
                        cancelled: result.is_no_result(),
                    };
                    ensure_gemini(&mut messages).tool_calls.push(call);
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

    /// Serialize `(metadata, messages)` into the `ConversationRecord` JSONL bytes.
    fn build_jsonl(
        session_id: &str,
        project_hash: &str,
        started_at: DateTime<Utc>,
        messages: &[GemMessage],
    ) -> AhResult<Vec<u8>> {
        let start_iso = started_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let metadata = serde_json::json!({
            "sessionId": session_id,
            "projectHash": project_hash,
            "startTime": start_iso,
            "lastUpdated": start_iso,
            "kind": "main",
        });

        let mut lines: Vec<String> = Vec::with_capacity(messages.len() + 1);
        lines.push(serde_json::to_string(&metadata).map_err(|e| {
            ah_core::Error::generic(format!("serialize gemini session metadata: {e}"))
        })?);

        let mut clock = started_at;
        for message in messages {
            clock += chrono::Duration::seconds(1);
            let ts = clock.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

            let record = if message.role == "user" {
                serde_json::json!({
                    "id": message_id(),
                    "type": "user",
                    "content": message.text,
                    "timestamp": ts,
                })
            } else {
                let tool_calls: Vec<serde_json::Value> = message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        if call.cancelled {
                            return serde_json::json!({
                                "id": call.id,
                                "name": call.name,
                                "args": call.args,
                                "result": [{
                                    "functionResponse": {
                                        "id": call.id,
                                        "name": call.name,
                                        "response": { "error": Self::CANCELLED_CALL_ERROR },
                                    }
                                }],
                                "status": "cancelled",
                                "timestamp": ts,
                            });
                        }
                        serde_json::json!({
                            "id": call.id,
                            "name": call.name,
                            "args": call.args,
                            "result": call.result,
                            "status": if call.is_error { "error" } else { "success" },
                            "timestamp": ts,
                        })
                    })
                    .collect();
                let mut record = serde_json::json!({
                    "id": message_id(),
                    "type": "gemini",
                    "content": message.text,
                    "timestamp": ts,
                    "model": ah_domain_types::model_defaults::provider_model("google"),
                });
                if !tool_calls.is_empty() {
                    record["toolCalls"] = serde_json::Value::Array(tool_calls);
                }
                record
            };

            lines.push(serde_json::to_string(&record).map_err(|e| {
                ah_core::Error::generic(format!("serialize gemini message record: {e}"))
            })?);
        }

        let mut out = lines.join("\n");
        out.push('\n');
        Ok(out.into_bytes())
    }

    /// Parse a `ConversationRecord` JSONL back into `(session_id, cwd, messages)`.
    /// Used by [`Self::trim_session_file`] and [`Self::inject_message`].
    /// Rebuild `session_content` with the user turn `message` appended. The
    /// header names `session` when it is given (a blank field of it falls
    /// back to what the header read names), else the session and project the
    /// header read names.
    fn append_user_turn(
        session_content: &mut SessionFileContent,
        message: &str,
        session: Option<SessionFileIdentity<'_>>,
    ) -> AhResult<()> {
        let (recorded_id, recorded_hash, mut messages) = Self::read_jsonl(&session_content.bytes)?;
        let session_id = session
            .map(|session| session.session_id.trim())
            .filter(|id| !id.is_empty())
            .map_or(recorded_id, str::to_string);
        let project_hash = session
            .map(|session| session.cwd.to_string_lossy().into_owned())
            .filter(|cwd| !cwd.is_empty())
            .map_or(recorded_hash, |cwd| Self::project_hash(&cwd));
        messages.push(GemMessage {
            role: "user",
            text: message.to_string(),
            tool_calls: Vec::new(),
        });
        let out = Self::build_jsonl(&session_id, &project_hash, Utc::now(), &messages)?;
        session_content.bytes = out;
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
        Ok(())
    }

    fn read_jsonl(bytes: &[u8]) -> AhResult<(String, String, Vec<GemMessage>)> {
        let text = String::from_utf8_lossy(bytes);
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());

        let metadata_line = lines
            .next()
            .ok_or_else(|| ah_core::Error::generic("empty gemini session file".to_string()))?;
        let metadata: serde_json::Value = serde_json::from_str(metadata_line)
            .map_err(|e| ah_core::Error::generic(format!("parse gemini metadata: {e}")))?;
        let session_id = metadata
            .get("sessionId")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let project_hash = metadata
            .get("projectHash")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        let mut messages = Vec::new();
        for line in lines {
            let value: serde_json::Value = serde_json::from_str(line)
                .map_err(|e| ah_core::Error::generic(format!("parse gemini message: {e}")))?;
            let role = match value.get("type").and_then(|t| t.as_str()) {
                Some("user") => "user",
                Some("gemini") => "gemini",
                _ => continue,
            };
            let text = value
                .get("content")
                .map(crate::session_watchers::gemini::part_list_to_text)
                .unwrap_or_default();
            let mut tool_calls = Vec::new();
            if let Some(calls) = value.get("toolCalls").and_then(|c| c.as_array()) {
                for call in calls {
                    let status = call.get("status").and_then(|s| s.as_str()).unwrap_or_default();
                    tool_calls.push(ToolCallRec {
                        id: call.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
                        name: call
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        args: call.get("args").cloned().unwrap_or_else(|| serde_json::json!({})),
                        result: call
                            .get("result")
                            .map(|r| match r {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default(),
                        is_error: status.eq_ignore_ascii_case("error"),
                        cancelled: status.eq_ignore_ascii_case("cancelled"),
                    });
                }
            }
            messages.push(GemMessage {
                role,
                text,
                tool_calls,
            });
        }

        Ok((session_id, project_hash, messages))
    }
}

impl AgentSessionWriter for GeminiSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Gemini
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
        let project_hash = Self::project_hash(&cwd);
        let messages = self.events_to_messages(timeline, up_to_event_index);
        let bytes = Self::build_jsonl(
            &session_id,
            &project_hash,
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
        let (session_id, project_hash, messages) = Self::read_jsonl(&bytes)?;
        let keep = std::cmp::min(up_to_event_index, messages.len());
        let trimmed = &messages[..keep];
        let out = Self::build_jsonl(&session_id, &project_hash, Utc::now(), trimmed)?;
        Ok(SessionFileContent::with_auto_checksum(out, JSONL_MIME_TYPE))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        Self::append_user_turn(session_content, message, None)
    }

    /// The injection rewrites the metadata header, whose `sessionId` and
    /// `projectHash` (of the cwd) it then takes from `session`, the fork the
    /// forker allocated, rather than from the header it read.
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

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // Gemini keeps its auto-session under ~/.gemini/tmp/<projId>/chats/. The
        // per-project id is resolved by gemini's projects registry. Returning
        // the global temp root lets discovery cover both legacy hash-based and
        // current slug-based project directories.
        dirs_home().join(".gemini").join("tmp")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ObservedEventKind, ToolResult as AhToolResult};
    use std::path::PathBuf;

    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "sess-test-1".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_model("gemini-2.5-pro")
        .with_provider("google");
        let mut timeline = ObservedEventTimeline::new(AgentType::Gemini, metadata);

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

    /// Gemini identifies one project by TWO spellings, and a fork must produce
    /// BOTH correctly — they are not interchangeable:
    ///
    /// * the `projects.json` key and the `.project_root` ownership markers are
    ///   `ProjectRegistry.normalizePath(cwd)` — `path.resolve`, **lower-cased on
    ///   `win32`**;
    /// * the transcript's `projectHash` is `sha256(Storage.getProjectRoot())` —
    ///   the **real-cased** cwd, folded nowhere.
    ///
    /// Regression, on the registry half: `prepare_gemini_session_path` used to
    /// seed the key verbatim on every platform, so on Windows real gemini looked
    /// up a lower-cased key AH had never written, claimed a fresh slug, and
    /// `--resume <session-id>` found nothing. This test lives here rather than in
    /// `ah-core` because it is the only place that can see both halves at once:
    /// `ah-core` writes the registry, `ah-agents` writes the transcript.
    ///
    /// It fails against the old code on Windows (the folded key is absent from
    /// the registry), and it fails on EVERY platform against the over-broad
    /// "fold both identities" fix, because the hash is asserted over the
    /// real-cased path.
    #[test]
    #[serial_test::parallel(env)]
    fn gemini_fork_writes_a_folded_registry_key_and_a_real_cased_project_hash() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let workspace = temp.path().join("MiXeD-Case Gemini Project");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&workspace).expect("workspace");

        // Gemini resolves the cwd it is launched with; `dunce::canonicalize`
        // reproduces what POSIX `getcwd(3)` / Node's `process.cwd()` hand it,
        // without Windows' `\\?\` verbatim prefix.
        let real_cased = dunce::canonicalize(&workspace)
            .expect("canonicalize workspace")
            .to_string_lossy()
            .into_owned();
        // `ProjectRegistry.normalizePath`, re-derived from the upstream JS so
        // this constrains the product rather than agreeing with it.
        let expected_key = if cfg!(windows) {
            real_cased.to_lowercase()
        } else {
            real_cased.clone()
        };

        let session_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let started_at =
            DateTime::<Utc>::from_timestamp(1_700_000_000, 0).expect("fixed timestamp");

        // --- identity 1: the registry key + ownership markers (folded on win32)
        let session_path =
            ah_core::prepare_gemini_session_path(&home, &workspace, session_id, started_at)
                .expect("prepare gemini session path");

        let registry: serde_json::Value = serde_json::from_slice(
            &std::fs::read(home.join(".gemini").join("projects.json")).expect("read registry"),
        )
        .expect("parse registry");
        let projects = registry["projects"].as_object().expect("projects object");
        let slug = projects
            .get(&expected_key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_else(|| {
                panic!(
                    "gemini looks up {expected_key:?}; registry holds {:?}",
                    projects.keys().collect::<Vec<_>>()
                )
            })
            .to_string();
        for marker in [
            home.join(".gemini").join("tmp").join(&slug).join(".project_root"),
            home.join(".gemini").join("history").join(&slug).join(".project_root"),
        ] {
            assert_eq!(
                std::fs::read_to_string(&marker).expect("read marker"),
                expected_key,
                "{} must hold the normalized project root",
                marker.display()
            );
        }
        assert_eq!(
            ah_core::agent_paths::gemini_project_key(&workspace),
            expected_key,
            "the shared key helper and the seeded registry must agree by construction"
        );

        // --- identity 2: the transcript's projectHash (never folded)
        let metadata = SessionMetadata::new(session_id.to_string(), PathBuf::from(&real_cased));
        let mut timeline = ObservedEventTimeline::new(AgentType::Gemini, metadata);
        timeline.push_event(ObservedEvent::new(
            "e0".to_string(),
            ObservedEventKind::UserMessage {
                content: "Continue this branch.".to_string(),
            },
            0,
        ));
        let content = GeminiSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate session file");
        std::fs::create_dir_all(session_path.parent().expect("chats dir")).expect("chats dir");
        std::fs::write(&session_path, &content.bytes).expect("write transcript");

        let lines = parse_lines(&content.bytes);
        let project_hash = lines[0]["projectHash"].as_str().expect("projectHash").to_string();
        assert_eq!(
            project_hash,
            format!("{:x}", Sha256::digest(real_cased.as_bytes())),
            "projectHash is sha256 over the REAL-CASED project root"
        );

        // --- and the two must actually differ where gemini makes them differ,
        //     otherwise this test could pass with both halves conflated.
        if cfg!(windows) {
            assert_ne!(
                expected_key, real_cased,
                "fixture must have a foldable component, or nothing is proven"
            );
            assert_ne!(
                project_hash,
                format!("{:x}", Sha256::digest(expected_key.as_bytes())),
                "hashing the folded key is the mirror-image bug"
            );
        } else {
            assert_eq!(expected_key, real_cased);
            assert!(
                expected_key.contains("MiXeD-Case Gemini Project"),
                "the mixed case must survive verbatim off Windows: {expected_key}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type_and_extension() {
        let w = GeminiSessionWriter::new();
        assert_eq!(w.agent_type(), AgentType::Gemini);
        assert_eq!(w.file_extension(), "jsonl");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_name_mapping() {
        assert_eq!(map_tool_name_to_gemini("Bash"), "run_shell_command");
        assert_eq!(map_tool_name_to_gemini("Read"), "read_file");
        assert_eq!(map_tool_name_to_gemini("writeFile"), "write_file");
        assert_eq!(map_tool_name_to_gemini("editFile"), "replace");
        assert_eq!(map_tool_name_to_gemini("Grep"), "search_file_content");
        assert_eq!(map_tool_name_to_gemini("listDir"), "list_directory");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generated_record_shapes() {
        let w = GeminiSessionWriter::new();
        let timeline = create_test_timeline();
        let content = w
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(content.mime_type, JSONL_MIME_TYPE);
        assert!(content.verify_checksum());

        let lines = parse_lines(&content.bytes);
        // metadata + user + one grouped gemini message
        assert_eq!(lines.len(), 3, "lines: {lines:#?}");
        assert_eq!(lines[0]["sessionId"], "sess-test-1");
        assert_eq!(
            lines[0]["projectHash"],
            "9dad1e4e08b0b11cbcd860257e8bdfa6b8e5f01790e10a6a0b1f4870c13e686b"
        );
        assert_eq!(lines[1]["type"], "user");
        assert_eq!(lines[1]["content"], "List files and read main");
        assert_eq!(lines[2]["type"], "gemini");
        assert_eq!(lines[2]["content"], "I'll help you with that task.");
        let calls = lines[2]["toolCalls"].as_array().expect("toolCalls");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["name"], "run_shell_command");
        assert_eq!(calls[0]["args"]["command"], "ls -la");
        assert_eq!(calls[0]["result"], "file1.txt\nfile2.txt");
        assert_eq!(calls[0]["status"], "success");
        assert_eq!(calls[1]["name"], "read_file");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_error_tool_status() {
        let metadata = SessionMetadata::new("s".to_string(), PathBuf::from("/ws"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Gemini, metadata);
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
        let content = GeminiSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let lines = parse_lines(&content.bytes);
        let calls = lines[1]["toolCalls"].as_array().unwrap();
        assert_eq!(calls[0]["status"], "error");
        assert_eq!(calls[0]["result"], "No such file");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_thinking_skipped() {
        let metadata = SessionMetadata::new("s".to_string(), PathBuf::from("/ws"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Gemini, metadata);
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
        let content = GeminiSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let lines = parse_lines(&content.bytes);
        assert_eq!(lines.len(), 2); // metadata + one gemini message
        assert_eq!(lines[1]["content"], "the answer");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_out_of_bounds() {
        let w = GeminiSessionWriter::new();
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
        let w = GeminiSessionWriter::new();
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
        assert_eq!(lines.len(), 2); // metadata + user
        assert_eq!(lines[1]["type"], "user");

        // Inject appends a user turn.
        let mut content = full;
        let before_lines = parse_lines(&content.bytes);
        let before = before_lines.len();
        let project_hash = before_lines[0]["projectHash"].clone();
        w.inject_message(&mut content, "Please continue.").expect("inject");
        let after = parse_lines(&content.bytes);
        assert_eq!(after.len(), before + 1);
        assert_eq!(after.last().unwrap()["type"], "user");
        assert_eq!(after.last().unwrap()["content"], "Please continue.");
        assert!(content.verify_checksum());
        assert_eq!(after[0]["projectHash"], project_hash);
    }

    /// Write -> read via the production Gemini read watcher yields the same
    /// observed events (write->read identity).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_write_read_round_trip_via_watcher() {
        use crate::session_watchers::{GeminiSessionWatcher, SessionEntryType, SessionFileWatcher};
        use tokio::time::{Duration, timeout};

        let w = GeminiSessionWriter::new();
        let timeline = create_test_timeline();
        let content = w
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("session-xyz.jsonl");
        std::fs::write(&path, &content.bytes).unwrap();

        let mut watcher = GeminiSessionWatcher::new(path.clone());
        let mut rx = watcher.start(false).await.expect("start watcher");

        let mut entries = Vec::new();
        // header + user + agent + tooluse + toolresult + tooluse + toolresult = 7
        for _ in 0..7 {
            match timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ev)) => entries.push(ev.entry_type),
                _ => break,
            }
        }
        watcher.stop().await.expect("stop");

        assert_eq!(entries.len(), 7, "entries: {entries:#?}");
        assert!(matches!(
            &entries[0],
            SessionEntryType::SessionHeader { .. }
        ));
        assert!(
            matches!(&entries[1], SessionEntryType::UserMessage { content } if content == "List files and read main")
        );
        assert!(matches!(&entries[2], SessionEntryType::AgentMessage { .. }));
        assert!(matches!(
            &entries[3],
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "run_shell_command"
        ));
        assert!(matches!(&entries[4], SessionEntryType::ToolResult { is_error, .. } if !*is_error));
        assert!(matches!(
            &entries[5],
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "read_file"
        ));
        assert!(matches!(&entries[6], SessionEntryType::ToolResult { .. }));
    }

    /// The injection rewrites the metadata header, which a turn injected for
    /// a session (`inject_message_for`) makes name that session and the
    /// project of its cwd.
    #[test]
    #[serial_test::parallel(env)]
    fn an_injected_turn_names_the_session_it_is_injected_for() {
        let w = GeminiSessionWriter::new();
        let timeline = create_test_timeline();
        let fork_id = "4c6e8a0b-2d4f-4b6c-8d0e-1f3a5b7c9d2e";
        let session = SessionFileIdentity::new(fork_id, Path::new("/srv/fork-workspace"));

        for up_to in [0, timeline.len()] {
            let mut content =
                w.generate_session_file(&timeline, up_to, &timeline.session).expect("generate");
            let before = parse_lines(&content.bytes).len();
            w.inject_message_for(&mut content, "Please continue.", session).expect("inject");
            let lines = parse_lines(&content.bytes);
            assert_eq!(lines.len(), before + 1, "{up_to}");
            assert_eq!(lines[0]["sessionId"], fork_id, "{up_to}");
            assert_eq!(
                lines[0]["projectHash"],
                GeminiSessionWriter::project_hash("/srv/fork-workspace"),
                "{up_to}"
            );
            assert_eq!(lines.last().unwrap()["content"], "Please continue.");
            assert!(content.verify_checksum());
        }
    }
}
