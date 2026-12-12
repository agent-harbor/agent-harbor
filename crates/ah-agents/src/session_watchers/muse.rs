// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Muse Code (`muse`) session file watcher.
//!
//! [`MuseSessionWatcher`] follows one Muse session log and turns its records
//! into [`SessionFileEvent`]s. The format, with every record type the reader
//! knows and why most of them convert to no event, is documented in
//! `docs/research/Muse-Session-File-Format.md`.
//!
//! # Session file location
//!
//! ```text
//! $XDG_DATA_HOME/muse/sessions/<YYYY>/<MM>/<DD>/<session-uuidv7>/session.jsonl
//! ```
//!
//! (`$XDG_DATA_HOME` defaults to `~/.local/share` on macOS as on Linux.) A
//! child (subagent or reminder) session writes a log of the same format under
//! its parent's `subagent/<child-uuid>/session.jsonl`.
//!
//! # Line format
//!
//! Each line is either a **record** — the envelope `muse exec --json` streams
//! (`schema_version`, `id`, `stream`, `sequence`, `payload_type`, `payload`,
//! …) — or a **transaction frame** (`retained_frame`, `children[]`), whose
//! children carry records as escaped JSON (`record_json`). The reader unwraps
//! frames and reads their records in `child_index` order, so a frame's records
//! are converted exactly like plain ones.
//!
//! The conversation lives in `runtime.session` records whose payload is a run
//! event (`payload.kind == "run"`, `payload.event.kind`):
//!
//! | `event.kind`                    | Event                                   |
//! |---------------------------------|-----------------------------------------|
//! | `started`                       | `UserMessage` (`prompt`)                |
//! | `assistant_message_committed`   | `AgentMessage` (`text`)                 |
//! | `reasoning_committed`           | thinking `AgentMessage` (`text`)        |
//! | `assistant_tool_calls_committed`| one `ToolUse` per `tool_calls[]`        |
//! | `tool_result_batch_committed`   | one `ToolResult` per `results[]`        |
//!
//! The first `runtime.session.metadata` record becomes the `SessionHeader`
//! (the session id is the record's session stream id; the working directory
//! is its `workspace_root`).
//!
//! # Tool ids
//!
//! A `ToolUse` carries the provider's `call_id` (the model's function-call id,
//! which the LLM API proxy also sees) and its `ToolResult` the same id from
//! `tool_call_id`, so event fusion pairs them with the proxied request. A
//! result is an error when the tool did not run to completion: its
//! `tool_batch.effect.terminal` record (written before the result batch)
//! reported `outcome.kind == "failed"`, or its task ended `failed` or
//! `cancelled` (an aborted approval, a cancelled run), or — failing those
//! records — Muse's result text says so (`tool failed: …`, `tool cancelled`,
//! `tool approval cancelled`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherError,
    SessionWatcherResult,
};

/// The text Muse 1.4.8 puts before the error of a failed tool in the result
/// it hands the model.
const FAILED_TOOL_RESULT_PREFIX: &str = "tool failed: ";
/// The whole result text of a tool Muse 1.4.8 cancelled before it ran: the
/// run was cancelled, or its approval was aborted.
const CANCELLED_TOOL_RESULTS: &[&str] = &["tool cancelled", "tool approval cancelled"];

/// Whether `path` is a Muse session log:
/// `…/muse/sessions/<YYYY>/<MM>/<DD>/<uuid>/session.jsonl`, or a child
/// session's log below one (`…/<uuid>/subagent/<child-uuid>/session.jsonl`).
pub fn is_muse_session_log(path: &str) -> bool {
    let path = path.replace('\\', "/");
    path.contains("/muse/sessions/") && path.ends_with("/session.jsonl")
}

/// The records one `session.jsonl` line holds: the line itself for a record,
/// or a transaction frame's children in `child_index` order. A child whose
/// `record_json` does not parse is an error naming the frame.
pub fn records_of_line(line: &Value) -> Result<Vec<Value>, String> {
    let Some(children) = line.get("retained_frame").and(line.get("children")) else {
        return Ok(vec![line.clone()]);
    };
    let Some(children) = children.as_array() else {
        return Err("transaction frame whose children are not an array".to_string());
    };
    let mut ordered: Vec<(u64, &Value)> = children
        .iter()
        .enumerate()
        .map(|(position, child)| {
            let index = child.get("child_index").and_then(Value::as_u64).unwrap_or(position as u64);
            (index, child)
        })
        .collect();
    ordered.sort_by_key(|(index, _)| *index);
    // Each child's `record_json` is a JSON document nested in the line, and
    // the framing counted it only at its length. The parsed children are held
    // together, so they share one record's parse budget (SEC-681): a child
    // that would take the frame past it is refused before it is parsed.
    let budget = crate::session_watchers::JsonlFramingLimits::SESSION_WATCHERS.max_parse_bytes;
    let mut spent = 0u64;
    ordered
        .into_iter()
        .map(|(index, child)| {
            let json = child
                .get("record_json")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("transaction frame child {index} has no record_json"))?;
            let remaining = budget.saturating_sub(spent);
            let cost = super::jsonl_framing::json_parse_cost(json.as_bytes(), remaining);
            if cost > remaining {
                return Err(format!(
                    "transaction frame child {index} would take the frame past its parse budget"
                ));
            }
            spent += cost;
            serde_json::from_str(json)
                .map_err(|e| format!("transaction frame child {index} is not a record: {e}"))
        })
        .collect()
}

/// The run event of a `runtime.session` record (`payload.kind == "run"`):
/// its `event` object.
fn run_event(record: &Value) -> Option<&Value> {
    if record.get("payload_type").and_then(Value::as_str) != Some("runtime.session") {
        return None;
    }
    let payload = record.get("payload")?;
    (payload.get("kind").and_then(Value::as_str) == Some("run"))
        .then(|| payload.get("event"))
        .flatten()
}

/// Parse a tool call's `args`, which Muse stores as a JSON string.
fn parse_tool_arguments(arguments: Option<&Value>) -> Value {
    match arguments {
        Some(Value::String(raw)) => crate::session_watchers::parse_embedded_json(raw)
            .unwrap_or_else(|| Value::String(raw.clone())),
        Some(other) => other.clone(),
        None => Value::Object(serde_json::Map::new()),
    }
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

/// The state a reader of one Muse session log keeps across its lines.
#[derive(Debug, Default)]
pub struct MuseRecordParser {
    /// Provider call ids of the tools that did not complete.
    failed_calls: HashSet<String>,
    /// The provider call id of each tool task Muse named one for (tool
    /// effects and approval requests carry both).
    task_calls: HashMap<String, String>,
    /// Whether the `SessionHeader` was emitted.
    header_emitted: bool,
}

impl MuseRecordParser {
    /// A parser for a log read from its first line.
    pub fn new() -> Self {
        Self::default()
    }

    /// Convert one `session.jsonl` line, read at `line_offset`, into events.
    ///
    /// A record the reader knows and deliberately does not convert yields no
    /// event ([`MuseSessionWatcher::no_event_reason`] names why); a record of
    /// a type it does not know yields an `Unknown` event, so format drift is
    /// visible instead of silently dropped.
    pub fn parse_line(
        &mut self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let line: Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse Muse session.jsonl line: {e}"),
            })?;
        let records = records_of_line(&line).map_err(|message| SessionWatcherError::JsonParse {
            offset: line_offset,
            message,
        })?;

        let mut entries = Vec::new();
        for record in &records {
            let converted = self.convert_record(record);
            if converted.is_empty() && MuseSessionWatcher::no_event_reason(record).is_none() {
                entries.push(SessionEntryType::Unknown {
                    description: format!(
                        "Unknown Muse record type: {}",
                        describe_record_type(record)
                    ),
                });
            }
            entries.extend(converted);
        }

        let mut events: Vec<SessionFileEvent> = entries
            .into_iter()
            .map(|entry| {
                SessionFileEvent::new(
                    format!("muse-{}", Uuid::new_v4()),
                    entry,
                    line_offset,
                    AgentType::Muse,
                )
                .with_raw_json(json_line.to_string())
            })
            .collect();
        super::number_record_parts(&mut events);
        Ok(events)
    }

    fn convert_record(&mut self, record: &Value) -> Vec<SessionEntryType> {
        let payload_type = record.get("payload_type").and_then(Value::as_str).unwrap_or_default();
        match payload_type {
            "runtime.session.metadata" if !self.header_emitted => {
                self.header_emitted = true;
                vec![session_header(record)]
            }
            "tool_batch.effect.started" => {
                let effect = record.get("payload").and_then(|payload| payload.get("record"));
                if let Some(effect) = effect {
                    self.link_task(effect, "call_id");
                }
                Vec::new()
            }
            "tool_batch.effect.terminal" => {
                let effect = record.get("payload").and_then(|payload| payload.get("record"));
                let failed = effect
                    .and_then(|effect| effect.get("outcome"))
                    .and_then(|outcome| outcome.get("kind"))
                    .and_then(Value::as_str)
                    == Some("failed");
                if let (true, Some(call_id)) = (
                    failed,
                    effect.and_then(|effect| non_empty_str(effect, "call_id")),
                ) {
                    self.failed_calls.insert(call_id.to_string());
                }
                Vec::new()
            }
            "runtime.session" => match run_event(record) {
                Some(event) => self.convert_run_event(event),
                None => {
                    self.observe_task_state(record);
                    Vec::new()
                }
            },
            _ => Vec::new(),
        }
    }

    /// Remember the call id of the task `object` names (`task_id`, and the
    /// call id under `call_key`).
    fn link_task(&mut self, object: &Value, call_key: &str) {
        if let (Some(task), Some(call)) = (
            non_empty_str(object, "task_id"),
            non_empty_str(object, call_key),
        ) {
            self.task_calls.insert(task.to_string(), call.to_string());
        }
    }

    /// Track the tool tasks of a `runtime.session` approval or task record:
    /// an approval request names its task's call, and a task that ends
    /// `failed` or `cancelled` marks that call's result an error.
    fn observe_task_state(&mut self, record: &Value) {
        let Some(payload) = record.get("payload") else {
            return;
        };
        let Some(event) = payload.get("event") else {
            return;
        };
        match payload.get("kind").and_then(Value::as_str) {
            Some("approval") if event.get("kind").and_then(Value::as_str) == Some("requested") => {
                self.link_task(event, "tool_call_id");
            }
            Some("task")
                if matches!(
                    event.get("kind").and_then(Value::as_str),
                    Some("failed" | "cancelled")
                ) =>
            {
                let call = non_empty_str(event, "task_id")
                    .or_else(|| non_empty_str(payload, "task_id"))
                    .and_then(|task| self.task_calls.get(task))
                    .cloned();
                if let Some(call) = call {
                    self.failed_calls.insert(call);
                }
            }
            _ => {}
        }
    }

    fn convert_run_event(&self, event: &Value) -> Vec<SessionEntryType> {
        match event.get("kind").and_then(Value::as_str).unwrap_or_default() {
            "started" => non_empty_str(event, "prompt")
                .map(|prompt| SessionEntryType::UserMessage {
                    content: prompt.to_string(),
                })
                .into_iter()
                .collect(),
            "assistant_message_committed" => non_empty_str(event, "text")
                .map(|text| SessionEntryType::AgentMessage {
                    content: text.to_string(),
                    is_thinking: false,
                })
                .into_iter()
                .collect(),
            // Reasoning with readable text (an encrypted-only item has a
            // reason, `unreadable-reasoning`, in `no_event_reason`).
            "reasoning_committed" => non_empty_str(event, "text")
                .map(|text| SessionEntryType::AgentMessage {
                    content: text.to_string(),
                    is_thinking: true,
                })
                .into_iter()
                .collect(),
            "assistant_tool_calls_committed" => event
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|calls| {
                    calls
                        .iter()
                        .map(|call| SessionEntryType::ToolUse {
                            tool_name: non_empty_str(call, "name").unwrap_or("unknown").to_string(),
                            tool_id: non_empty_str(call, "call_id")
                                .or_else(|| non_empty_str(call, "id"))
                                .map(str::to_string),
                            args: parse_tool_arguments(call.get("args")),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            "tool_result_batch_committed" => event
                .get("results")
                .and_then(Value::as_array)
                .map(|results| {
                    results
                        .iter()
                        .filter_map(|result| {
                            let tool_id = non_empty_str(result, "tool_call_id")?.to_string();
                            let content = result
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let is_error = self.failed_calls.contains(&tool_id)
                                || content.starts_with(FAILED_TOOL_RESULT_PREFIX)
                                || CANCELLED_TOOL_RESULTS.contains(&content.as_str());
                            Some(SessionEntryType::ToolResult {
                                tool_id,
                                content,
                                is_error,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

/// The `SessionHeader` of a `runtime.session.metadata` record.
fn session_header(record: &Value) -> SessionEntryType {
    let session_id = record
        .get("stream")
        .filter(|stream| stream.get("kind").and_then(Value::as_str) == Some("session"))
        .and_then(|stream| stream.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let metadata = record
        .get("payload")
        .and_then(|payload| payload.get("record"))
        .cloned()
        .unwrap_or(Value::Null);
    let cwd = metadata
        .get("workspace_root")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    SessionEntryType::SessionHeader {
        session_id,
        cwd,
        metadata,
    }
}

/// `payload_type`, and the run, task or session event kind of a
/// `runtime.session` record, for an `Unknown` event's description.
fn describe_record_type(record: &Value) -> String {
    let payload_type = record.get("payload_type").and_then(Value::as_str).unwrap_or("<none>");
    let payload = record.get("payload");
    let kind = payload.and_then(|payload| payload.get("kind")).and_then(Value::as_str);
    let event_kind = payload
        .and_then(|payload| payload.get("event"))
        .and_then(|event| event.get("kind"))
        .and_then(Value::as_str);
    match (kind, event_kind) {
        (Some(kind), Some(event)) => format!("{payload_type} {kind}/{event}"),
        (Some(kind), None) => format!("{payload_type} {kind}"),
        (None, Some(event)) => format!("{payload_type} {event}"),
        (None, None) => payload_type.to_string(),
    }
}

/// Muse Code session file watcher.
///
/// Monitors one `session.jsonl` and emits [`SessionFileEvent`]s for the
/// session header, user prompts, assistant messages, tool calls and tool
/// results (see the module documentation).
#[derive(Debug)]
pub struct MuseSessionWatcher {
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    offset: Arc<AtomicU64>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl MuseSessionWatcher {
    /// Create a watcher for a Muse `session.jsonl`.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            parse_failures: EntryParseFailures::new(),
            shutdown_tx: None,
        }
    }

    /// Why this reader deliberately converts `record` — one record of a
    /// `session.jsonl` line, a frame's child or the line itself — to no
    /// event, or `None` when it converts the record or does not know its
    /// type (`docs/research/Muse-Session-File-Format.md` § "Record
    /// catalogue"). The import audit counts such a record as `ignored` under
    /// the reason.
    ///
    /// `record` may also be a whole transaction frame line: it then has the
    /// reason of its first record when every record it carries has one (1.4.8
    /// frames carry only the permission records), and `None` otherwise.
    pub fn no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        use IgnoredRecordReason as Reason;
        if record.get("retained_frame").is_some() {
            let reasons: Option<Vec<_>> =
                records_of_line(record).ok()?.iter().map(Self::no_event_reason).collect();
            return reasons?.first().copied();
        }
        let payload_type = record.get("payload_type").and_then(Value::as_str)?;
        let reason = match payload_type {
            // Session identity and state beside the conversation. The first
            // metadata record is the session header; the later ones (one per
            // process that opens the session) repeat it.
            "runtime.session.metadata"
            | "runtime.session.route_facts"
            | "runtime.session.capture_selection"
            | "runtime.mcp_tool_identity_catalog"
            | "runtime.session_start.intake_v3"
            | "run.model.configured"
            | "session.opened.observed"
            | "session.started"
            | "session.resumed"
            | "session.name.changed"
            | "session.end"
            | "session.workspace_branch.observed"
            | "session.startup_phases.observed" => Reason::SessionMetadata,
            // The permission profile and approval posture (the records the
            // `session_permission_transaction` frames carry).
            "runtime.session.permission_format_declared"
            | "runtime.session.permission_profile_committed"
            | "runtime.session.permission_command_settled"
            | "runtime.approval_reconfigure" => Reason::RuntimeState,
            // The input queue: a command (prompt, rename) received and
            // settled, and the user intent it became. The prompt itself is
            // the run's `started` event.
            "runtime.command_intake.received"
            | "runtime.command_intake.session_name.received"
            | "runtime.command_intake.settled"
            | "runtime.user_intent.accepted"
            | "runtime.user_intent.materialized"
            | "runtime.retained_fact" => Reason::QueueLog,
            // Task and tool-effect lifecycle (proposed … completed, a tool's
            // output chunks): the call and its result are the run's
            // `assistant_tool_calls_committed` and
            // `tool_result_batch_committed` events.
            "runtime.session.task"
            | "runtime.session.task_source_committed"
            | "tool_batch.effect.started"
            | "tool_batch.effect.terminal"
            | "approval_wait.effect.started"
            | "approval_wait.effect.terminal"
            // Muse 1.4.8+: the host's load and the session's resident memory
            // when they crossed a threshold (`payload.record`: `level`,
            // `load_avg_1m_hundredths`, `rss_tree_bytes`). Runtime telemetry,
            // not a turn.
            | "session.resource_pressure.observed" => Reason::Telemetry,
            // Muse 1.4.8+: a slash command the user ran in the TUI
            // (`payload.record.command`, the command's name only, such as
            // `/usage`; no arguments and no reply are logged). A local UI
            // command, like Claude Code's `system/local_command`: no model
            // turn, so a session that only ran one holds nothing to convert.
            "command.invoked" => Reason::UiNotice,
            "runtime.session" => return Self::runtime_session_no_event_reason(record),
            _ => return None,
        };
        Some(reason)
    }

    fn runtime_session_no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        use IgnoredRecordReason as Reason;
        let payload = record.get("payload")?;
        let event_kind = payload.get("event").and_then(|event| event.get("kind"));
        let event_kind = event_kind.and_then(Value::as_str).unwrap_or_default();
        match payload.get("kind").and_then(Value::as_str)? {
            "agent_tree_initialized" | "security_mode" => Some(Reason::SessionMetadata),
            "task" => Some(Reason::Telemetry),
            // An approval prompt and its decision: the call is the tool's
            // `ToolUse`, and what the decision did to it is its result.
            "approval" => Some(Reason::UiNotice),
            "run" => match event_kind {
                "started" if non_empty_str(&payload["event"], "prompt").is_none() => {
                    Some(Reason::EmptyContent)
                }
                "assistant_message_committed"
                    if non_empty_str(&payload["event"], "text").is_none() =>
                {
                    Some(Reason::EmptyContent)
                }
                "started"
                | "assistant_message_committed"
                | "assistant_tool_calls_committed"
                | "tool_result_batch_committed" => None,
                "context_block_diagnostic"
                | "context_block_updated"
                | "model_request_configured" => Some(Reason::Instructions),
                "provider_request_options_configured"
                | "model_input_trace_recorded"
                | "model_response_created" => Some(Reason::ApiRequestLog),
                "model_completed"
                | "goal_usage_attribution"
                | "resource_usage_sampled"
                | "task_stream_linked" => Some(Reason::Telemetry),
                // Hook runs, and a `request_user_input` question's prompt
                // and outcome (the question is the tool call, its answer the
                // tool result).
                "hook_run_started"
                | "hook_run_terminal"
                | "user_input_prompt_requested"
                | "user_input_prompt_settled" => Some(Reason::UiNotice),
                "reminder_proposal"
                | "reminder_reconciler_outcome"
                | "skill_reminder_decision"
                | "memory_reminder_child_session_linked" => Some(Reason::InjectedContext),
                "terminal" => Some(Reason::TurnBoundary),
                "run_fatal_error_classified" => Some(Reason::ErrorNotice),
                // The model's reasoning item: converted when it carries
                // readable `text`, else only the provider's encrypted body
                // (`encrypted_content`) is there, as for Codex's and Grok's
                // encrypted reasoning.
                "reasoning_committed" if non_empty_str(&payload["event"], "text").is_none() => {
                    Some(Reason::UnreadableReasoning)
                }
                "reasoning_committed" => None,
                _ => None,
            },
            _ => None,
        }
    }

    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        parse_failures: Arc<EntryParseFailures>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let mut records = MuseRecordParser::new();
        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(Arc::clone(&parse_failures), "MuseSessionWatcher");
        let mut buffer = vec![0u8; 8192];

        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            match open_session_file_async(&session_path).await {
                Ok(f) => break f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "MuseSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "MuseSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
                debug!("MuseSessionWatcher: Starting from end at offset {pos}");
            }
        }

        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            let current_offset = offset.load(Ordering::Relaxed);
            if let Err(e) = file.seek(SeekFrom::Start(current_offset)).await {
                warn!("MuseSessionWatcher: Error seeking: {e}");
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("MuseSessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);
                            records = MuseRecordParser::new();
                            if let Ok(f) = open_session_file_async(&session_path).await {
                                file = f;
                            }
                        } else if metadata.len() > current_offset {
                            // The path was replaced while the open handle
                            // sat at its old end; follow the path.
                            if let Ok(f) = open_session_file_async(&session_path).await {
                                file = f;
                            }
                        }
                    }
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(bytes_read) => {
                    trace!(
                        "MuseSessionWatcher: Read {bytes_read} bytes at offset {current_offset}"
                    );
                    for (line_offset, json_line) in parser.parse_new_content(&buffer[..bytes_read])
                    {
                        match records.parse_line(line_offset, &json_line) {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                parse_failures.record("MuseSessionWatcher", Some(line_offset), &e);
                            }
                        }
                    }
                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("MuseSessionWatcher: Error reading file: {e}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for MuseSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for MuseSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Muse
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        if self.running.load(Ordering::Relaxed) {
            return Err(SessionWatcherError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Watcher is already running",
            )));
        }

        let (event_tx, event_rx) = mpsc::channel(100);
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
        self.running.store(true, Ordering::Relaxed);
        self.shutdown_tx = Some(shutdown_tx);

        tokio::spawn(Self::watch_loop(
            self.session_path.clone(),
            self.running.clone(),
            self.offset.clone(),
            self.parse_failures.clone(),
            event_tx,
            shutdown_rx,
            start_from_end,
        ));

        debug!(
            "MuseSessionWatcher: Started watching {}",
            self.session_path.display()
        );
        Ok(event_rx)
    }

    async fn stop(&mut self) -> SessionWatcherResult<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.running.store(false, Ordering::Relaxed);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()).await;
        }
        debug!(
            "MuseSessionWatcher: Stopped watching {}",
            self.session_path.display()
        );
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn current_offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_watchers::{infer_agent_type_from_path, read_complete_session_file};

    /// A transaction frame's children are JSON documents nested in one line
    /// and held together (SEC-681): a dense `record_json` is refused before
    /// it is parsed, and so are children that only together cost more than
    /// one record's parse. A small frame still yields its records.
    #[test]
    fn a_costly_transaction_frame_child_is_not_parsed() {
        let dense = format!("[{}0]", "0,".repeat(15_000_000));
        let frame = serde_json::json!({
            "retained_frame": true,
            "children": [{"child_index": 0, "record_json": dense}],
        });
        // A parsed child is not printed: it would be millions of values.
        match records_of_line(&frame) {
            Ok(records) => panic!("the dense child was parsed ({} records)", records.len()),
            Err(error) => assert!(error.contains("child 0"), "{error}"),
        }

        let child = format!("[{}0]", "0,".repeat(1_000_000));
        let children: Vec<Value> = (0..20)
            .map(|index| serde_json::json!({"child_index": index, "record_json": child}))
            .collect();
        let frame = serde_json::json!({"retained_frame": true, "children": children});
        assert!(
            records_of_line(&frame).is_err(),
            "the children's total was not charged"
        );

        let frame = serde_json::json!({
            "retained_frame": true,
            "children": [{"child_index": 0, "record_json": "{\"a\":1}"}],
        });
        assert_eq!(
            records_of_line(&frame).expect("a small frame"),
            vec![serde_json::json!({"a": 1})]
        );
    }

    /// Muse Code 1.4.8 logs written by the real binary in a synthetic HOME
    /// (`tests/fixtures/muse/1.4.8/fixtures.json` names the version, the MSP
    /// schema fingerprint and the commands): two offline `--provider echo`
    /// turns of one session, and one turn against the scenario LLM mock
    /// (`tests/scenarios/e2e/muse-session-tools.yaml`) with three tool calls.
    /// All content is invented.
    const ECHO_FIXTURE: &str = "tests/fixtures/muse/1.4.8/echo/session.jsonl";
    const TOOLS_FIXTURE: &str = "tests/fixtures/muse/1.4.8/tools/session.jsonl";

    fn fixture(relative: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative)
    }

    /// Read a whole log through the watcher, as `ah session-file` does, and
    /// fail on any line the watcher could not parse.
    async fn read_log(path: PathBuf) -> Vec<SessionFileEvent> {
        let mut watcher = MuseSessionWatcher::new(path.clone());
        let failures = watcher.entry_parse_failures().expect("the watcher counts failures");
        let events = read_complete_session_file(&mut watcher).await.expect("read the log");
        assert_eq!(
            failures.count(),
            0,
            "{} has lines the watcher could not parse at {:?}",
            path.display(),
            failures.offsets()
        );
        events
    }

    /// The conversation of a log: user and agent messages, in order.
    fn messages(events: &[SessionFileEvent]) -> Vec<(&'static str, String)> {
        events
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => Some(("user", content.clone())),
                SessionEntryType::AgentMessage { content, .. } => Some(("agent", content.clone())),
                _ => None,
            })
            .collect()
    }

    fn assert_no_unknown(events: &[SessionFileEvent]) {
        let unknown: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::Unknown { description } => Some(description.clone()),
                _ => None,
            })
            .collect();
        assert!(
            unknown.is_empty(),
            "records the reader does not know: {unknown:?}"
        );
    }

    /// The session-stream `sequence` of every record of a log, frames
    /// unwrapped by [`records_of_line`], in file order.
    fn session_sequences(log: &str) -> Vec<u64> {
        log.lines()
            .flat_map(|line| {
                records_of_line(&serde_json::from_str(line).expect("a JSON line"))
                    .expect("the line's records")
            })
            .filter(|record| record["stream"]["kind"] == "session")
            .map(|record| record["sequence"].as_u64().expect("a sequence"))
            .collect()
    }

    /// The Muse M5 verification test `test_muse_watcher_parses_echo_session`.
    ///
    /// The watcher turns a real echo-provider `session.jsonl` into the
    /// session header and the user and agent messages of both turns, in
    /// order. Transaction frames are read in place: the session stream's
    /// records, frames' children included, are numbered 1..N without a gap
    /// in the order the reader sees them, and a conversation record wrapped
    /// in a frame converts exactly like the plain one. Every record of the
    /// log is either converted or one the reader deliberately skips
    /// (no `Unknown` event). When the real `muse` is installed, a log it
    /// writes now is read the same way, so drift in the binary shows here.
    ///
    /// @spec docs/research/Muse-Session-File-Format.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_watcher_parses_echo_session() {
        let path = fixture(ECHO_FIXTURE);
        let log = std::fs::read_to_string(&path).expect("read the echo fixture");
        let events = read_log(path).await;

        assert!(
            matches!(
                &events[0].entry_type,
                SessionEntryType::SessionHeader { session_id, cwd, metadata }
                    if session_id == "01a17e1a-cd87-76d1-a186-dd70af55880e"
                        && cwd == "/home/muse-fixture/ws"
                        && metadata["provider_id"] == "echo"
                        && metadata["build"]["semver"] == "1.4.8"
            ),
            "{:?}",
            events[0].entry_type
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.entry_type, SessionEntryType::SessionHeader { .. }))
                .count(),
            1,
            "the resumed process repeats the metadata record, not the header"
        );
        assert_eq!(
            messages(&events),
            vec![
                ("user", "Say hello to the invented fixture".to_string()),
                (
                    "agent",
                    "echo: Say hello to the invented fixture".to_string()
                ),
                ("user", "Second invented turn".to_string()),
                ("agent", "echo: Second invented turn".to_string()),
            ]
        );
        assert_no_unknown(&events);
        assert!(events.iter().all(|event| event.agent_type == AgentType::Muse));

        // Frames are read in place: the fixture has two, and with their
        // children the session stream is numbered without a gap.
        assert_eq!(
            log.lines().filter(|line| line.contains("\"retained_frame\"")).count(),
            2
        );
        let sequences = session_sequences(&log);
        assert_eq!(sequences, (1..=sequences.len() as u64).collect::<Vec<_>>());

        // A conversation record inside a frame converts like the plain one.
        let reply = log
            .lines()
            .find(|line| line.contains("\"assistant_message_committed\""))
            .expect("the fixture's first reply");
        let framed = serde_json::json!({
            "retained_frame": "session_permission_transaction",
            "frame_schema_version": 1,
            "outer_log_ordinal": 9,
            "transaction_id": "00000000-0000-7000-8000-000000000001",
            "children": [
                { "child_index": 1, "record_json": reply },
                { "child_index": 0, "record_json": log.lines().find(|line| line.contains("\"runtime.session\"") && line.contains("\"kind\":\"started\"")).expect("the first prompt") },
            ],
            "content_sha256": "sha256:00",
        })
        .to_string();
        let framed_events = MuseRecordParser::new()
            .parse_line(7, &framed)
            .expect("parse the framed records");
        assert_eq!(
            messages(&framed_events),
            vec![
                ("user", "Say hello to the invented fixture".to_string()),
                (
                    "agent",
                    "echo: Say hello to the invented fixture".to_string()
                ),
            ],
            "child_index orders a frame's records"
        );
        assert_eq!(
            framed_events
                .iter()
                .map(|event| (event.file_offset, event.record_part))
                .collect::<Vec<_>>(),
            vec![(7, 0), (7, 1)]
        );

        let Some(muse) = live::muse_binary() else {
            ci_skip_tracker::skip_void!(live::NO_MUSE);
        };
        let scratch = tempfile::TempDir::new().expect("temp dir");
        // On macOS Muse keeps a store under the password-database home that
        // the synthetic HOME does not move; the wrapper denies it.
        let muse =
            match crate::test_support::muse_seatbelt::confine_real_muse(&muse, scratch.path()) {
                Ok(muse) => muse,
                Err(reason) => ci_skip_tracker::skip_void!(reason.as_str()),
            };
        let written = live::echo_session(&muse, scratch.path(), "Invented live echo prompt");
        assert_eq!(infer_agent_type_from_path(&written), AgentType::Muse);
        let live_events = read_log(written).await;
        assert!(matches!(
            live_events[0].entry_type,
            SessionEntryType::SessionHeader { .. }
        ));
        assert_eq!(
            messages(&live_events),
            vec![
                ("user", "Invented live echo prompt".to_string()),
                ("agent", "echo: Invented live echo prompt".to_string()),
            ]
        );
        assert_no_unknown(&live_events);
    }

    /// The Muse M5 verification test `test_muse_watcher_tool_events_carry_tool_id`.
    ///
    /// The mock-driven fixture (three scripted calls: a `read_file` that
    /// succeeds, one of a missing file, and a `write_file`) converts to one
    /// `ToolUse` per call carrying the provider `call_id` the scenario
    /// scripted, and one `ToolResult` per call with the same id, after its
    /// call. The missing file's result is an error (its effect ended
    /// `failed`); the others are not.
    ///
    /// @spec docs/research/Muse-Session-File-Format.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_muse_watcher_tool_events_carry_tool_id() {
        let events = read_log(fixture(TOOLS_FIXTURE)).await;
        assert_no_unknown(&events);

        let uses: Vec<(usize, String, Option<String>, Value)> = events
            .iter()
            .enumerate()
            .filter_map(|(index, event)| match &event.entry_type {
                SessionEntryType::ToolUse {
                    tool_name,
                    tool_id,
                    args,
                } => Some((index, tool_name.clone(), tool_id.clone(), args.clone())),
                _ => None,
            })
            .collect();
        let results: Vec<(usize, String, String, bool)> = events
            .iter()
            .enumerate()
            .filter_map(|(index, event)| match &event.entry_type {
                SessionEntryType::ToolResult {
                    tool_id,
                    content,
                    is_error,
                } => Some((index, tool_id.clone(), content.clone(), *is_error)),
                _ => None,
            })
            .collect();

        let expected = [
            (
                "muse-read-notes-1",
                "read_file",
                serde_json::json!({"path": "notes.txt"}),
                false,
            ),
            (
                "muse-read-missing-2",
                "read_file",
                serde_json::json!({"path": "missing.txt"}),
                true,
            ),
            (
                "muse-write-summary-3",
                "write_file",
                serde_json::json!({"path": "summary.txt", "content": "periwinkle\n"}),
                false,
            ),
        ];
        assert_eq!(uses.len(), expected.len(), "{uses:?}");
        assert_eq!(results.len(), expected.len(), "{results:?}");
        for ((id, name, args, is_error), (use_at, use_name, use_id, use_args)) in
            expected.iter().zip(&uses)
        {
            assert_eq!(use_id.as_deref(), Some(*id));
            assert_eq!(use_name, name);
            assert_eq!(use_args, args);
            let (result_at, _, _, result_error) = results
                .iter()
                .find(|(_, result_id, _, _)| result_id == id)
                .unwrap_or_else(|| panic!("no ToolResult for {id}: {results:?}"));
            assert!(result_at > use_at, "{id}: the result precedes its call");
            assert_eq!(result_error, is_error, "{id}");
        }
        assert!(
            results[0].2.contains("The code word is periwinkle."),
            "{:?}",
            results[0].2
        );
        assert!(
            results[1].2.starts_with(FAILED_TOOL_RESULT_PREFIX),
            "{:?}",
            results[1].2
        );

        assert_eq!(
            messages(&events),
            vec![
                (
                    "user",
                    "Read notes.txt and missing.txt, then write the code word to summary.txt"
                        .to_string()
                ),
                ("agent", "Reading notes.txt.".to_string()),
                (
                    "agent",
                    "The code word periwinkle is now in summary.txt.".to_string()
                ),
            ]
        );
    }

    /// Without the effect record (a log cut before it, or a result batch on
    /// its own), the `tool failed: ` prefix still marks the error.
    #[test]
    #[serial_test::parallel(env)]
    fn a_failed_result_without_its_effect_record_is_still_an_error() {
        let batch = r#"{"schema_version":1,"stream":{"kind":"session","id":"s"},"sequence":1,"payload_type":"runtime.session","payload":{"kind":"run","run_id":"r","event":{"kind":"tool_result_batch_committed","results":[{"tool_call_index":0,"tool_call_id":"c1","text":"tool failed: invented"},{"tool_call_index":1,"tool_call_id":"c2","text":"ok"}]}}}"#;
        let events = MuseRecordParser::new().parse_line(0, batch).expect("parse");
        let errors: Vec<_> = events
            .iter()
            .map(|event| match &event.entry_type {
                SessionEntryType::ToolResult {
                    tool_id, is_error, ..
                } => (tool_id.clone(), *is_error),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            errors,
            vec![("c1".to_string(), true), ("c2".to_string(), false)]
        );
    }

    /// An aborted approval (the shapes Muse 1.4.8 wrote for `exec
    /// --approval-mode untrusted` with nobody to approve, invented content):
    /// the approval request names the task's call, the task ends
    /// `cancelled`, and that call's result is an error although its text
    /// does not start with `tool failed: `. The approval and question
    /// records themselves convert to no event, for a reason.
    #[test]
    #[serial_test::parallel(env)]
    fn an_aborted_approval_makes_its_result_an_error() {
        let record = |payload_type: &str, payload: Value| {
            serde_json::json!({
                "schema_version": 1,
                "stream": {"kind": "session", "id": "s"},
                "sequence": 1,
                "payload_type": payload_type,
                "payload": payload,
            })
            .to_string()
        };
        let lines = [
            record(
                "runtime.session",
                serde_json::json!({"kind": "approval", "run_id": "r", "event": {
                    "kind": "requested", "pending_action_id": "t1", "task_id": "t1",
                    "tool_call_id": "invented-bash-1", "tool_name": "bash"}}),
            ),
            record(
                "approval_wait.effect.started",
                serde_json::json!({"kind": "approval_wait_effect", "run_id": "r", "record": {
                    "kind": "started", "pending_action_id": "t1", "task_id": "t1",
                    "tool_call_id": "invented-bash-1", "tool_name": "bash"}}),
            ),
            record(
                "runtime.session",
                serde_json::json!({"kind": "approval", "run_id": "r", "event": {
                    "kind": "decision_applied", "pending_action_id": "t1", "decision": "abort",
                    "policy_result": "deny"}}),
            ),
            record(
                "runtime.session",
                serde_json::json!({"kind": "task", "run_id": "r", "task_id": "t1", "event": {
                    "kind": "cancelled", "task_id": "t1", "reason": "pending approval cancelled"}}),
            ),
            record(
                "runtime.session",
                serde_json::json!({"kind": "run", "run_id": "r", "event": {
                    "kind": "user_input_prompt_settled", "prompt_id": "t2",
                    "tool_call_id": "invented-question-2", "outcome": "cancelled",
                    "reason": "headless_auto_resolve"}}),
            ),
            record(
                "runtime.session",
                serde_json::json!({"kind": "run", "run_id": "r", "event": {
                    "kind": "tool_result_batch_committed", "results": [
                        {"tool_call_index": 0, "tool_call_id": "invented-bash-1",
                         "text": "invented approval refusal"},
                        {"tool_call_index": 1, "tool_call_id": "invented-question-2",
                         "text": "{\"status\":\"cancelled\",\"answers\":[]}"}]}}),
            ),
        ];
        let mut parser = MuseRecordParser::new();
        let mut results = Vec::new();
        for (offset, line) in lines.iter().enumerate() {
            for event in parser.parse_line(offset as u64, line).expect("parse") {
                match event.entry_type {
                    SessionEntryType::ToolResult {
                        tool_id, is_error, ..
                    } => {
                        results.push((tool_id, is_error));
                    }
                    other => panic!("only the results convert: {other:?}"),
                }
            }
        }
        assert_eq!(
            results,
            vec![
                ("invented-bash-1".to_string(), true),
                ("invented-question-2".to_string(), false),
            ]
        );
    }

    /// A record type the reader does not know is an `Unknown` event, not a
    /// silent gap; a known non-conversation record is skipped with a reason.
    #[test]
    #[serial_test::parallel(env)]
    fn unknown_records_surface_and_known_ones_name_their_reason() {
        let unknown = r#"{"schema_version":1,"stream":{"kind":"session","id":"s"},"sequence":1,"payload_type":"future.record","payload":{}}"#;
        let events = MuseRecordParser::new().parse_line(0, unknown).expect("parse");
        assert!(
            matches!(&events[..], [event] if matches!(&event.entry_type, SessionEntryType::Unknown { description } if description.contains("future.record"))),
            "{events:?}"
        );

        let reason = |line: &str| {
            MuseSessionWatcher::no_event_reason(&serde_json::from_str(line).expect("JSON"))
                .map(IgnoredRecordReason::as_str)
        };
        assert_eq!(
            reason(r#"{"payload_type":"session.end","payload":{}}"#),
            Some("session-metadata")
        );
        assert_eq!(
            reason(
                r#"{"payload_type":"runtime.session","payload":{"kind":"run","event":{"kind":"terminal"}}}"#
            ),
            Some("turn-boundary")
        );
        assert_eq!(
            reason(
                r#"{"payload_type":"runtime.session","payload":{"kind":"run","event":{"kind":"assistant_message_committed","text":"hi"}}}"#
            ),
            None
        );
        assert_eq!(reason(r#"{"payload_type":"future.record"}"#), None);
    }

    /// FSA2m, m1-mini (Muse 1.4.8 and 1.4.14, invented content in the
    /// structural shapes the audit found): a slash command run in the TUI
    /// (`command.invoked`) and a resource-pressure sample are known records
    /// with a reason, so a session that only ran `/usage` holds nothing but
    /// its header (an empty session, not a conversion failure). A
    /// `reasoning_committed` run event with only an encrypted body is
    /// unreadable reasoning; one with text converts to thinking. Before the
    /// fix all three were `Unknown` events.
    #[test]
    #[serial_test::parallel(env)]
    fn fsa2m_command_pressure_and_reasoning_records_are_decided() {
        let record = |payload_type: &str, payload: Value| {
            serde_json::json!({
                "schema_version": 1,
                "id": "01a00000-0000-7000-8000-000000000001",
                "stream": {"kind": "session", "id": "01a00000-0000-7000-8000-0000000000aa"},
                "sequence": 1,
                "recorded_at": 1_793_117_048_208_043_u64,
                "record_type": "event",
                "durability": "durable",
                "causation_id": null,
                "payload_type": payload_type,
                "payload_schema_version": 1,
                "payload": payload,
            })
            .to_string()
        };
        let session = "01a00000-0000-7000-8000-0000000000aa";
        let command = record(
            "command.invoked",
            serde_json::json!({"kind": "command_invoked", "record": {
                "schema_version": 1, "session_id": session, "command": "/usage"}}),
        );
        let pressure = record(
            "session.resource_pressure.observed",
            serde_json::json!({"kind": "resource_pressure", "record": {
                "schema_version": 1, "session_id": session, "level": "warn",
                "load_avg_1m_hundredths": 900, "rss_tree_bytes": 1_000_000}}),
        );
        let reasoning = |text: &str| {
            record(
                "runtime.session",
                serde_json::json!({"kind": "run", "run_id": "r", "source_run_record_id": "x",
                    "source_run_record_sequence": 3, "event": {
                        "kind": "reasoning_committed", "message_id": "m", "provider_item_id": "rs_1",
                        "response_id": "resp_1", "encrypted_content": "aW52ZW50ZWQ=", "text": text}}),
            )
        };
        let encrypted = reasoning("");
        let readable = reasoning("invented reasoning summary");

        let reason = |line: &str| {
            MuseSessionWatcher::no_event_reason(&serde_json::from_str(line).expect("JSON"))
                .map(IgnoredRecordReason::as_str)
        };
        assert_eq!(reason(&command), Some("ui-notice"));
        assert_eq!(reason(&pressure), Some("telemetry"));
        assert_eq!(reason(&encrypted), Some("unreadable-reasoning"));
        assert_eq!(reason(&readable), None);

        let mut parser = MuseRecordParser::new();
        for line in [&command, &pressure, &encrypted] {
            let events = parser.parse_line(0, line).expect("parse");
            assert!(events.is_empty(), "no event, and not `Unknown`: {events:?}");
        }
        let events = parser.parse_line(0, &readable).expect("parse");
        assert!(
            matches!(&events[..], [event] if matches!(&event.entry_type,
                SessionEntryType::AgentMessage { content, is_thinking: true }
                    if content == "invented reasoning summary")),
            "{events:?}"
        );

        // A session that only ran `/usage`: its header and nothing else, so
        // a one-shot read is an empty session (Native-Session-Migration.md
        // R2), not a refusal.
        let header = record(
            "runtime.session.metadata",
            serde_json::json!({"kind": "metadata", "record": {"workspace_root": "/work/proj"}}),
        );
        let mut parser = MuseRecordParser::new();
        let mut events = Vec::new();
        for line in [&header, &command, &pressure] {
            events.extend(parser.parse_line(0, line).expect("parse"));
        }
        assert!(
            crate::session_watchers::one_shot::holds_recognized_records(&AgentType::Muse, &events),
            "{events:?}"
        );
    }

    /// Every record of both fixtures, frames' children included, converts or
    /// names its reason: the catalogue in the research document is complete
    /// for what 1.4.8 writes.
    #[test]
    #[serial_test::parallel(env)]
    fn every_fixture_record_converts_or_names_its_reason() {
        for relative in [ECHO_FIXTURE, TOOLS_FIXTURE] {
            let log = std::fs::read_to_string(fixture(relative)).expect("fixture");
            let mut parser = MuseRecordParser::new();
            for line in log.lines() {
                for record in
                    records_of_line(&serde_json::from_str(line).expect("JSON")).expect("records")
                {
                    let converts = !parser.convert_record(&record).is_empty();
                    assert!(
                        converts || MuseSessionWatcher::no_event_reason(&record).is_some(),
                        "{relative}: {}",
                        describe_record_type(&record)
                    );
                }
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_muse_infer_agent_type_from_path() {
        for path in [
            "/home/user/.local/share/muse/sessions/2026/10/27/01a17e1a-cd87-76d1-a186-dd70af55880e/session.jsonl",
            "/Users/dev/.local/share/muse/sessions/2026/10/27/01a17e1a-cd87-76d1-a186-dd70af55880e/subagent/01a17e1a-d405-7221-b2b8-2822dee29841/session.jsonl",
            "C:\\Users\\dev\\.local\\share\\muse\\sessions\\2026\\10\\27\\01a17e1a-cd87-76d1-a186-dd70af55880e\\session.jsonl",
        ] {
            assert_eq!(
                infer_agent_type_from_path(Path::new(path)),
                AgentType::Muse,
                "{path}"
            );
        }
        for path in [
            "/home/user/.local/share/muse/sessions/2026/10/27/x/cli-1.log",
            "/home/user/.local/share/muse/tui-history.jsonl",
            "/home/user/notes/session.jsonl",
        ] {
            assert_ne!(
                infer_agent_type_from_path(Path::new(path)),
                AgentType::Muse,
                "{path}"
            );
        }
    }

    /// The real `muse`, run offline with its echo provider in a throwaway
    /// HOME (file credential backend, telemetry off, every proxy variable on
    /// a dead loopback port), behind the Seatbelt wrapper on macOS
    /// (`crate::test_support::muse_seatbelt`).
    mod live {
        use ah_process_output::ReliableOutput;
        use std::path::{Path, PathBuf};

        pub(super) const NO_MUSE: &str = "`muse` (Muse Code) is not on PATH and AH_MUSE_BINARY \
            is unset; the fixture part of this test ran, the live echo-provider part needs the \
            real binary. It joins the dev shell in \
            milestones/Muse-Build-Integration.milestones.org M12.";

        pub(super) fn muse_binary() -> Option<PathBuf> {
            match std::env::var_os("AH_MUSE_BINARY") {
                Some(pinned) if !pinned.is_empty() => Some(pinned.into()),
                _ => which::which("muse").ok(),
            }
        }

        /// Run one echo turn and return the `session.jsonl` it wrote.
        pub(super) fn echo_session(muse: &Path, scratch: &Path, prompt: &str) -> PathBuf {
            let home = scratch.join("home");
            let workspace = scratch.join("ws");
            for dir in [home.join("tmp"), workspace.clone()] {
                std::fs::create_dir_all(dir).expect("create the synthetic home");
            }
            let output = std::process::Command::new(muse)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("XDG_DATA_HOME", home.join(".local/share"))
                .env("XDG_CACHE_HOME", home.join(".cache"))
                .env("TMPDIR", home.join("tmp"))
                .env("CODEX_HOME", home.join(".codex"))
                .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
                .env("TBH_CREDENTIAL_BACKEND", "file")
                .env("TBH_DISABLE_TELEMETRY", "1")
                .env("HTTPS_PROXY", "http://127.0.0.1:9")
                .env("HTTP_PROXY", "http://127.0.0.1:9")
                .env("ALL_PROXY", "http://127.0.0.1:9")
                .current_dir(&workspace)
                .args([
                    "exec",
                    "--provider",
                    "echo",
                    "--json",
                    "--approval-mode",
                    "never",
                    "--approval-judge",
                    "off",
                    "--trust-workspace",
                    "--disable-reminders",
                    "--no-foreign-personal-context",
                    prompt,
                ])
                .stdin(std::process::Stdio::null())
                .reliable_output()
                .expect("run muse exec --provider echo");
            assert!(
                output.status.success(),
                "muse exec failed: {}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            let sessions = home.join(".local/share/muse/sessions");
            let mut logs = Vec::new();
            let mut pending = vec![sessions];
            while let Some(dir) = pending.pop() {
                for entry in std::fs::read_dir(&dir).expect("read the session tree") {
                    let path = entry.expect("entry").path();
                    if path.is_dir() {
                        pending.push(path);
                    } else if path.file_name().is_some_and(|name| name == "session.jsonl") {
                        logs.push(path);
                    }
                }
            }
            assert_eq!(logs.len(), 1, "one session log expected: {logs:?}");
            logs.remove(0)
        }
    }
}
