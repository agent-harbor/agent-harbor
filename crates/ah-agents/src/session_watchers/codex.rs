// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex Session File Watcher
//!
//! This module provides [`CodexSessionWatcher`] for monitoring Codex CLI
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! Codex session files are stored at:
//! ```text
//! ~/.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<session-id>.jsonl
//! ```
//!
//! The directory structure organizes sessions by date.
//!
//! # Entry Format
//!
//! Each line in the JSONL file contains a [`CodexRolloutLine`] with a timestamp
//! and an item (session_meta, message, local_shell_call, function_call, or event_msg).
//!
//! Rollouts written before Codex 0.32 (May to September 2025) have no
//! envelope: an untyped `SessionMeta` header line, bare `ResponseItem` lines
//! and `record_type: "state"` snapshots. They are read too; see
//! `docs/research/Codex-Session-File-Format.md` § "Legacy rollouts".
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::CodexSessionWatcher;
//! use std::path::PathBuf;
//!
//! let path = PathBuf::from("/home/user/.codex/sessions/2025/01/15/rollout-2025-01-15T12-00-00-session.jsonl");
//! let mut watcher = CodexSessionWatcher::new(path);
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IncrementalJsonlParser, SessionEntryType,
    SessionFileEvent, SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
    reopen_session_file_if_size_changed,
};

// Re-export Codex session entry types for parsing
use crate::codex_session::{
    CodexContentBlock, CodexMessagePayload, CodexRolloutItem, CodexRolloutLine,
};
use serde::Deserialize as _;

/// Why a Codex rollout record deliberately projects to no event.
///
/// Every variant is a decision recorded in
/// `docs/research/Codex-Session-File-Format.md` § "Records that convert to no
/// event". [`CodexSessionWatcher::no_event_reason`] names it for one record,
/// so that the import audit can tell a record skipped by design from a lost
/// one. A record of a type the reader does not know is not here: it is
/// handed on as an `Unknown` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodexNoEventReason {
    /// `turn_context`, `compacted`, `world_state`, `token_usage_record`:
    /// model and runtime state, not a conversation turn.
    RuntimeState,
    /// `inter_agent_communication_metadata`: whether the inter-agent message
    /// in the next `response_item` started a turn for its recipient.
    InterAgentMetadata,
    /// `event_msg/user_message`: the UI copy of the prompt that the
    /// preceding `response_item` user message carries and converts.
    UserMessageEvent,
    /// Any other `event_msg` but `task_complete`: UI events that mirror
    /// response items.
    UiEvent,
    /// A user message that is exactly Codex's `<environment_context>` block.
    EnvironmentContext,
    /// A message, or a user-message event, with no text (an image-only
    /// prompt, or an empty one).
    EmptyContent,
    /// A `developer` or `system` message: the model's instructions.
    Instructions,
    /// A message of a role other than user, assistant, developer or system.
    OtherRole,
    /// Reasoning without readable text (only `encrypted_content`).
    UnreadableReasoning,
    /// A pre-0.32 `{"record_type": "state"}` snapshot.
    StateSnapshot,
    /// A `session_meta` without a session id, or a `response_item` without
    /// a payload.
    Incomplete,
}

impl CodexNoEventReason {
    /// A stable kebab-case name, for reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RuntimeState => "runtime-state",
            Self::InterAgentMetadata => "inter-agent-metadata",
            Self::UserMessageEvent => "user-message-event",
            Self::UiEvent => "ui-event",
            Self::EnvironmentContext => "environment-context",
            Self::EmptyContent => "empty-content",
            Self::Instructions => "instructions",
            Self::OtherRole => "other-role",
            Self::UnreadableReasoning => "unreadable-reasoning",
            Self::StateSnapshot => "state-snapshot",
            Self::Incomplete => "incomplete",
        }
    }
}

/// What one rollout record projects to.
enum Projection {
    Events(Vec<SessionFileEvent>),
    NoEvent(CodexNoEventReason),
}

/// Incrementally frame and project Codex rollout JSONL bytes.
///
/// This is the shared production parser for both a live
/// [`CodexSessionWatcher`] and consumers that inspect a completed rollout. It
/// deliberately returns one result per complete, non-empty JSONL record so a
/// caller can report a malformed record and continue with later records, as the
/// live watcher does. A single record can project to multiple events (for
/// example, a terminal legacy `local_shell_call` becomes `ToolUse` followed by
/// `ToolResult`) or no events when the record contains execution metadata.
#[derive(Debug)]
pub struct CodexSessionEventParser {
    jsonl: IncrementalJsonlParser,
}

impl CodexSessionEventParser {
    /// Create a parser whose next byte is at `start_offset` in the rollout.
    pub fn new(start_offset: u64) -> Self {
        Self {
            jsonl: IncrementalJsonlParser::new(start_offset),
        }
    }

    /// Project every complete JSONL record in `content`.
    ///
    /// Bytes after the final newline remain buffered. Call [`Self::finish`] only
    /// when the source is known to be complete; a live watcher must retain the
    /// partial record until the agent appends its terminator.
    pub fn parse_new_content(
        &mut self,
        content: &[u8],
    ) -> Vec<SessionWatcherResult<Vec<SessionFileEvent>>> {
        self.jsonl
            .parse_new_content(content)
            .into_iter()
            .map(|(line_offset, json_line)| {
                CodexSessionWatcher::project_entry(line_offset, &json_line)
            })
            .collect()
    }

    /// Project the final buffered record of a completed rollout, if any.
    ///
    /// JSON Lines permits the last value to omit a line terminator. Feeding a
    /// synthetic delimiter through the same incremental framer preserves the
    /// live parser's trimming and UTF-8 behavior. The parser's public offset is
    /// restored to the physical file length, so the synthetic byte can never
    /// leak into offsets reported to callers.
    pub fn finish(&mut self) -> Option<SessionWatcherResult<Vec<SessionFileEvent>>> {
        if !self.jsonl.has_partial_line() {
            return None;
        }

        let physical_end = self.jsonl.offset();
        let mut projected = self.parse_new_content(b"\n");
        self.jsonl.reset(physical_end);
        debug_assert!(projected.len() <= 1);
        projected.pop()
    }

    /// Return the physical byte offset consumed from the rollout.
    pub fn offset(&self) -> u64 {
        self.jsonl.offset()
    }

    /// Return whether an unterminated record is buffered.
    pub fn has_partial_record(&self) -> bool {
        self.jsonl.has_partial_line()
    }

    /// Clear buffered data and resume at a new physical file offset.
    pub fn reset(&mut self, new_offset: u64) {
        self.jsonl.reset(new_offset);
    }
}

/// How a watch loop reads its file: where it starts, and the test-only
/// pause before each read ([`CodexSessionWatcher::read_pause`]).
#[derive(Debug, Clone, Copy)]
struct WatchMode {
    start_from_end: bool,
    read_pause: Duration,
}

/// Codex session file watcher.
///
/// This watcher monitors a Codex rollout session file (JSONL format) and emits
/// [`SessionFileEvent`]s as new entries are written by the Codex CLI.
///
/// # Implementation Details
///
/// Similar to the Claude Code watcher, this uses polling-based file monitoring
/// for cross-platform compatibility. The watcher tracks the current file position
/// and only reads new content.
#[derive(Debug)]
pub struct CodexSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Current byte offset in the file
    offset: Arc<AtomicU64>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    /// A pause before every read after the first, for the tests that show a
    /// one-shot read does not depend on how fast the watcher runs (a starved
    /// watcher on a loaded host). Always zero outside those tests.
    read_pause: Duration,
    /// Shutdown signal sender
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl CodexSessionWatcher {
    /// Create a new Codex session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the rollout JSONL file to watch
    ///
    /// # Note
    ///
    /// The file does not need to exist when the watcher is created.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            parse_failures: EntryParseFailures::new(),
            read_pause: Duration::ZERO,
            shutdown_tx: None,
        }
    }

    /// Pause before every read after the first: a stand-in for a watcher task
    /// that the scheduler starves, which a test cannot produce on demand.
    #[cfg(test)]
    pub(crate) fn with_read_pause(mut self, pause: Duration) -> Self {
        self.read_pause = pause;
        self
    }

    /// Project one complete Codex rollout record into semantic events.
    ///
    /// Most entry types produce a single event, but `LocalShellCall` entries
    /// with output produce two events: a `ToolUse` followed by a `ToolResult`.
    /// This allows consumers to see both the tool invocation and its result.
    /// Records that carry no conversation produce no events, each for a
    /// documented [`CodexNoEventReason`]. A record of a type this reader does
    /// not know is handed on as one `Unknown` event with its raw line, never
    /// refused. Byte framing belongs to [`CodexSessionEventParser`], which is
    /// the reusable public API.
    fn project_entry(
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let raw_value: serde_json::Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse Codex rollout JSON: {}", e),
            })?;
        Ok(
            match Self::project_value(line_offset, json_line, &raw_value)? {
                Projection::Events(events) => events,
                Projection::NoEvent(_) => Vec::new(),
            },
        )
    }

    /// Why `record`, one parsed rollout line, projects to no event.
    ///
    /// `None` when the record projects to at least one event, or is refused.
    /// The answer comes from the same projection the watcher runs, so it can
    /// never disagree with what the reader does. The import audit uses it to
    /// tell a record skipped by design from a lost one
    /// (`specs/Fleet-Session-Archive.md` §6).
    pub fn no_event_reason(record: &serde_json::Value) -> Option<CodexNoEventReason> {
        match Self::project_value(0, "", record) {
            Ok(Projection::NoEvent(reason)) => Some(reason),
            Ok(Projection::Events(_)) | Err(_) => None,
        }
    }

    /// The `type` tags still read through [`CodexRolloutLine`]: the
    /// enveloped `message`, `local_shell_call`, `function_call` and
    /// `function_call_output` lines Agent Harbor's own older writers
    /// produced. (`session_meta`, `response_item` and `event_msg`, its other
    /// variants, are projected before that fallback.) A record of one of
    /// these types that does not deserialize is a real parse failure; a
    /// record of any other type is handed on as unknown.
    const ROLLOUT_LINE_FALLBACK_TYPES: &'static [&'static str] = &[
        "message",
        "local_shell_call",
        "function_call",
        "function_call_output",
    ];

    /// Project one parsed rollout record. See [`Self::project_entry`].
    fn project_value(
        line_offset: u64,
        json_line: &str,
        raw_value: &serde_json::Value,
    ) -> SessionWatcherResult<Projection> {
        match raw_value.get("type").and_then(|value| value.as_str()) {
            Some("session_meta") => {
                return Ok(
                    match Self::parse_current_session_meta(line_offset, json_line, raw_value) {
                        Some(event) => Projection::Events(vec![event]),
                        None => Projection::NoEvent(CodexNoEventReason::Incomplete),
                    },
                );
            }
            Some("event_msg")
                if raw_value.pointer("/payload/type").and_then(serde_json::Value::as_str)
                    == Some("task_complete") =>
            {
                let mut event = SessionFileEvent::new(
                    format!("turn-complete-{line_offset}"),
                    SessionEntryType::Unknown {
                        description: "Codex task_complete".into(),
                    },
                    line_offset,
                    AgentType::Codex,
                );
                event.raw_json = Some(json_line.to_owned());
                return Ok(Projection::Events(vec![event]));
            }
            Some("response_item") => {
                let Some(payload) = raw_value.get("payload") else {
                    return Ok(Projection::NoEvent(CodexNoEventReason::Incomplete));
                };
                return Ok(Self::project_response_item(line_offset, json_line, payload));
            }
            // A pre-0.32 rollout persists each `ResponseItem` bare, with its
            // own `type` tag and no `timestamp`/`payload` envelope.
            Some(item_type) if Self::is_legacy_bare_response_item(item_type, raw_value) => {
                return Ok(Self::project_response_item(
                    line_offset,
                    json_line,
                    raw_value,
                ));
            }
            // Untyped records only exist in pre-0.32 rollouts: the
            // `SessionMeta` header and `record_type` state snapshots.
            None => {
                if let Some(projection) =
                    Self::parse_legacy_untyped_line(line_offset, json_line, raw_value)
                {
                    return Ok(projection);
                }
            }
            Some(record_type) => {
                if let Some(reason) = Self::non_conversational_reason(record_type, raw_value) {
                    return Ok(Projection::NoEvent(reason));
                }
                // A Codex record (it has the `type` + `payload` envelope) of
                // a type this reader does not know: Codex adds record types
                // often (0.143 `world_state`, 0.144 the inter-agent
                // metadata, 0.153 `token_usage_record`). It is handed on
                // with its raw line, for the audit to report and an import
                // to carry, instead of failing the record. A line without
                // the envelope is not a Codex record and still fails below.
                if !Self::ROLLOUT_LINE_FALLBACK_TYPES.contains(&record_type)
                    && raw_value.get("payload").is_some()
                {
                    return Ok(Projection::Events(vec![Self::unknown_record_event(
                        line_offset,
                        json_line,
                        record_type,
                    )]));
                }
            }
        }

        let line = CodexRolloutLine::deserialize(raw_value).map_err(|e| {
            SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse CodexRolloutLine: {}", e),
            }
        })?;

        let mut events = Vec::new();

        // Convert the entry type and check if we need to emit additional events
        match &line.item {
            CodexRolloutItem::LocalShellCall { payload } => {
                // Always emit ToolUse for the shell call
                let tool_use_event_id = format!("codex-{}", Uuid::new_v4());
                let tool_use = SessionEntryType::ToolUse {
                    tool_name: "Bash".to_string(),
                    tool_id: Some(payload.call_id.clone()),
                    args: serde_json::json!({
                        "command": payload.action.command,
                        "cwd": payload.action.cwd,
                        "status": payload.status,
                    }),
                };

                let mut tool_use_event = SessionFileEvent::new(
                    tool_use_event_id,
                    tool_use,
                    line_offset,
                    AgentType::Codex,
                );
                tool_use_event.raw_json = Some(json_line.to_string());
                events.push(tool_use_event);

                // Terminal `local_shell_call` entries are complete once their
                // status is terminal. Codex may omit `output` for successful
                // file edits or quiet shell commands, but consumers still need
                // the matching ToolResult to close the tool call.
                if payload.output.is_some()
                    || payload.status == "completed"
                    || payload.status == "failed"
                {
                    let tool_result_event_id = format!("codex-{}", Uuid::new_v4());
                    let is_error = payload.status == "failed";
                    let tool_result = SessionEntryType::ToolResult {
                        tool_id: payload.call_id.clone(),
                        content: payload.output.clone().unwrap_or_default(),
                        is_error,
                    };

                    let mut tool_result_event = SessionFileEvent::new(
                        tool_result_event_id,
                        tool_result,
                        line_offset,
                        AgentType::Codex,
                    );
                    tool_result_event.raw_json = Some(json_line.to_string());
                    events.push(tool_result_event);
                }
            }
            CodexRolloutItem::Message { payload } => {
                // Check for tool_result content blocks in messages
                let entry_type = Self::convert_message_entry(payload);
                let event_id = format!("codex-{}", Uuid::new_v4());
                let mut event =
                    SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::Codex);
                event.raw_json = Some(json_line.to_string());
                events.push(event);
            }
            _ => {
                // For all other entry types, emit a single event
                let entry_type = Self::convert_entry_type(&line.item);
                let event_id = format!("codex-{}", Uuid::new_v4());
                let mut event =
                    SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::Codex);
                event.raw_json = Some(json_line.to_string());
                events.push(event);
            }
        }

        Ok(Projection::Events(events))
    }

    #[cfg(test)]
    fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        Self::project_entry(line_offset, json_line)
    }

    fn parse_current_session_meta(
        line_offset: u64,
        json_line: &str,
        raw_value: &serde_json::Value,
    ) -> Option<SessionFileEvent> {
        let payload = raw_value.get("payload")?;
        let meta = payload.get("meta").unwrap_or(payload);
        let session_id = meta.get("id").and_then(|value| value.as_str())?;
        let cwd = meta.get("cwd").and_then(|value| value.as_str()).unwrap_or_default();

        let mut event = SessionFileEvent::new(
            format!("codex-{}", Uuid::new_v4()),
            SessionEntryType::SessionHeader {
                session_id: session_id.to_string(),
                cwd: cwd.to_string(),
                metadata: Self::normalized_session_meta_metadata(payload, meta),
            },
            line_offset,
            AgentType::Codex,
        );
        event.raw_json = Some(json_line.to_string());
        Some(event)
    }

    fn normalized_session_meta_metadata(
        payload: &serde_json::Value,
        meta: &serde_json::Value,
    ) -> serde_json::Value {
        let mut metadata = payload.clone();

        if let Some(metadata_object) = metadata.as_object_mut() {
            if let Some(meta_object) = meta.as_object() {
                for (key, value) in meta_object {
                    metadata_object.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        } else {
            metadata = meta.clone();
        }

        metadata
    }

    /// Project one `ResponseItem` (the `payload` of a current
    /// `response_item` line, or a bare legacy line) to at most one event.
    fn project_response_item(
        line_offset: u64,
        json_line: &str,
        payload: &serde_json::Value,
    ) -> Projection {
        let entry_type = match Self::response_item_entry_type(payload) {
            Ok(entry_type) => entry_type,
            Err(reason) => return Projection::NoEvent(reason),
        };

        let mut event = SessionFileEvent::new(
            format!("codex-{}", Uuid::new_v4()),
            entry_type,
            line_offset,
            AgentType::Codex,
        );
        event.raw_json = Some(json_line.to_string());
        Projection::Events(vec![event])
    }

    /// Why a top-level record of `record_type` carries no conversation, or
    /// `None` when it may. The decisions are documented in
    /// `docs/research/Codex-Session-File-Format.md` § "Records that convert
    /// to no event".
    fn non_conversational_reason(
        record_type: &str,
        raw_value: &serde_json::Value,
    ) -> Option<CodexNoEventReason> {
        match record_type {
            // Model and runtime state rather than a conversation turn. Codex
            // 0.143 added `world_state`, and 0.153.3 persists response, turn
            // and thread token counters as `token_usage_record`.
            "turn_context" | "compacted" | "world_state" | "token_usage_record" => {
                Some(CodexNoEventReason::RuntimeState)
            }
            // `{"payload": {"trigger_turn": bool}}`, written by Codex
            // 0.144 onwards just before the `response_item` that carries an
            // inter-agent message (`Session::record_inter_agent_communication`
            // persists `InterAgentCommunicationMetadata` then the item, in
            // `codex-rs/core/src/session/mod.rs`). It only says whether that
            // message started a turn for its recipient.
            "inter_agent_communication_metadata" => Some(CodexNoEventReason::InterAgentMetadata),
            "event_msg" => Some(
                match raw_value.pointer("/payload/type").and_then(serde_json::Value::as_str) {
                    // The UI copy of a prompt. Codex persists the prompt as a
                    // `response_item` user message first, then emits this
                    // event (`record_user_prompt_and_emit_turn_item`, every
                    // release from 0.128.0 to 0.162.1); the prompt converts
                    // from the response item, once.
                    Some("user_message")
                        if raw_value
                            .pointer("/payload/message")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|message| !message.is_empty()) =>
                    {
                        CodexNoEventReason::UserMessageEvent
                    }
                    // An image- or audio-only prompt: no text to convert.
                    Some("user_message") => CodexNoEventReason::EmptyContent,
                    _ => CodexNoEventReason::UiEvent,
                },
            ),
            _ => None,
        }
    }

    /// One `Unknown` event carrying a record of a type this reader does not
    /// know, so the record reaches the audit and the import with its raw line.
    fn unknown_record_event(
        line_offset: u64,
        json_line: &str,
        record_type: &str,
    ) -> SessionFileEvent {
        let mut event = SessionFileEvent::new(
            format!("codex-{}", Uuid::new_v4()),
            SessionEntryType::Unknown {
                description: format!("Codex rollout record type: {record_type}"),
            },
            line_offset,
            AgentType::Codex,
        );
        event.raw_json = Some(json_line.to_string());
        event
    }

    /// The `ResponseItem` type tags a pre-0.32 rollout persisted bare.
    ///
    /// Codex filtered what it wrote with `is_persisted_response_item`
    /// (`codex-rs/core/src/rollout/policy.rs` before openai/codex#3380):
    /// `message`, `reasoning`, `local_shell_call`, `function_call`,
    /// `function_call_output`, `custom_tool_call` and
    /// `custom_tool_call_output`. `web_search_call` is listed as well so a
    /// rollout from a fork that persisted it is not refused.
    const LEGACY_BARE_RESPONSE_ITEM_TYPES: &'static [&'static str] = &[
        "message",
        "reasoning",
        "local_shell_call",
        "function_call",
        "function_call_output",
        "custom_tool_call",
        "custom_tool_call_output",
        "web_search_call",
    ];

    /// Is this line a bare legacy `ResponseItem`?
    ///
    /// The `payload` check keeps the envelope shapes Agent Harbor's own older
    /// writers produced (`{"timestamp", "type": "message", "payload"}`) on
    /// their [`CodexRolloutLine`] path.
    fn is_legacy_bare_response_item(item_type: &str, raw_value: &serde_json::Value) -> bool {
        raw_value.get("payload").is_none()
            && Self::LEGACY_BARE_RESPONSE_ITEM_TYPES.contains(&item_type)
    }

    /// Project an untyped pre-0.32 rollout line, or `None` when it is neither
    /// legacy shape (the caller then reports it as unparseable).
    ///
    /// - `{"record_type": "state", ...}`: a `SessionStateSnapshot` (empty, or
    ///   `previous_response_id` in May–July 2025 builds). It is resume
    ///   bookkeeping for the Responses API, not conversation, so it projects
    ///   to no event, exactly as Codex's own resume skipped it.
    /// - The first line, `SessionMetaWithGit`: `id` (the conversation UUID),
    ///   `timestamp`, `instructions` and an optional `git`
    ///   (`commit_hash`, `branch`, `repository_url`). It becomes the
    ///   `SessionHeader`; the header records no working directory. Its
    ///   timestamp is the session's start, so it stamps the event.
    fn parse_legacy_untyped_line(
        line_offset: u64,
        json_line: &str,
        raw_value: &serde_json::Value,
    ) -> Option<Projection> {
        // Only `state` is known; any other `record_type` is refused so that
        // the audit surfaces it instead of it vanishing as a no-event line.
        if let Some(record_type) = raw_value.get("record_type") {
            return (record_type.as_str() == Some("state"))
                .then_some(Projection::NoEvent(CodexNoEventReason::StateSnapshot));
        }
        if raw_value.get("payload").is_some() {
            return None;
        }
        let session_id = raw_value.get("id").and_then(serde_json::Value::as_str)?;
        let mut event = SessionFileEvent::new(
            format!("codex-{}", Uuid::new_v4()),
            SessionEntryType::SessionHeader {
                session_id: session_id.to_string(),
                cwd: String::new(),
                metadata: raw_value.clone(),
            },
            line_offset,
            AgentType::Codex,
        );
        // Codex formatted this as `...Z` but, from May 13 2025
        // (openai/codex#922), from the local clock: it can be off by the
        // host's UTC offset, which the file does not record.
        if let Some(started_at) = raw_value
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        {
            event.detected_at = started_at.with_timezone(&chrono::Utc);
        }
        event.raw_json = Some(json_line.to_string());
        Some(Projection::Events(vec![event]))
    }

    /// The semantic entry a `response_item` payload carries, or why it
    /// carries none.
    fn response_item_entry_type(
        payload: &serde_json::Value,
    ) -> Result<SessionEntryType, CodexNoEventReason> {
        let payload_type = payload.get("type").and_then(|value| value.as_str()).unwrap_or("");

        match payload_type {
            "message" => Self::convert_response_item_message(payload),
            "function_call" => {
                let tool_name =
                    payload.get("name").and_then(|value| value.as_str()).unwrap_or("unknown");
                let call_id = payload.get("call_id").and_then(|value| value.as_str()).unwrap_or("");
                let arguments =
                    payload.get("arguments").and_then(|value| value.as_str()).unwrap_or("{}");
                let args = serde_json::from_str(arguments)
                    .unwrap_or_else(|_| serde_json::json!({ "raw": arguments }));

                Ok(SessionEntryType::ToolUse {
                    tool_name: tool_name.to_string(),
                    tool_id: Some(call_id.to_string()),
                    args,
                })
            }
            "function_call_output" => {
                let call_id = payload.get("call_id").and_then(|value| value.as_str()).unwrap_or("");
                let output =
                    payload.get("output").and_then(|value| value.as_str()).unwrap_or_default();

                Ok(SessionEntryType::ToolResult {
                    tool_id: call_id.to_string(),
                    content: output.to_string(),
                    is_error: false,
                })
            }
            "local_shell_call" => {
                let call_id = payload.get("call_id").and_then(|value| value.as_str()).unwrap_or("");
                let status =
                    payload.get("status").and_then(|value| value.as_str()).unwrap_or_default();
                let action = payload.get("action");
                // Codex's `LocalShellExecAction` records `command` as an argv
                // array and the directory as `working_directory`
                // (`codex-rs/protocol/src/models.rs`); Agent Harbor's own
                // writers used a command string and `cwd`.
                let command = match action.and_then(|action| action.get("command")) {
                    Some(serde_json::Value::String(command)) => command.clone(),
                    Some(serde_json::Value::Array(argv)) => {
                        shell_words::join(argv.iter().map(|arg| arg.as_str().unwrap_or_default()))
                    }
                    _ => String::new(),
                };
                let cwd = action
                    .and_then(|action| {
                        action.get("cwd").or_else(|| action.get("working_directory"))
                    })
                    .and_then(|value| value.as_str());

                Ok(SessionEntryType::ToolUse {
                    tool_name: "Bash".to_string(),
                    tool_id: Some(call_id.to_string()),
                    args: serde_json::json!({
                        "command": command,
                        "cwd": cwd,
                        "status": status,
                    }),
                })
            }
            "reasoning" => {
                let content = payload
                    .get("content")
                    .and_then(Self::response_item_text_from_value)
                    .or_else(|| {
                        payload.get("summary").and_then(Self::response_item_text_from_value)
                    })
                    .unwrap_or_default();

                // Reasoning with only `encrypted_content` (opaque, server
                // encrypted) has no text to convert.
                if content.is_empty() {
                    Err(CodexNoEventReason::UnreadableReasoning)
                } else {
                    Ok(SessionEntryType::AgentMessage {
                        content,
                        is_thinking: true,
                    })
                }
            }
            other => Ok(SessionEntryType::Unknown {
                description: format!("Codex response_item type: {other}"),
            }),
        }
    }

    fn convert_response_item_message(
        payload: &serde_json::Value,
    ) -> Result<SessionEntryType, CodexNoEventReason> {
        let role = payload.get("role").and_then(|value| value.as_str()).unwrap_or("assistant");
        let content = payload
            .get("content")
            .and_then(Self::response_item_text_from_value)
            .unwrap_or_default();

        if content.is_empty() {
            return Err(CodexNoEventReason::EmptyContent);
        }

        match role {
            // Codex 0.144 emits its automatically generated terminal context as
            // a user-role response item immediately before the real prompt.
            // It is execution metadata, not semantic user input, and recording
            // it would add a spurious UserInput to every native AHR turn.
            "user" if Self::is_terminal_environment_context(&content) => {
                Err(CodexNoEventReason::EnvironmentContext)
            }
            "user" => Ok(SessionEntryType::UserMessage { content }),
            "assistant" => Ok(SessionEntryType::AgentMessage {
                content,
                is_thinking: false,
            }),
            // Current rollouts persist the assembled developer instructions as
            // another response-item message. They are inputs to the model, not
            // assistant output, so they must not become recorded Thoughts.
            "developer" | "system" => Err(CodexNoEventReason::Instructions),
            _ => Err(CodexNoEventReason::OtherRole),
        }
    }

    /// Identify the terminal metadata block injected by current Codex builds.
    ///
    /// Requiring the complete outer wrapper keeps an ordinary user prompt that
    /// merely mentions `<environment_context>` visible as semantic input while
    /// covering platform-specific variations in the fields Codex puts inside.
    /// This intentionally mirrors Codex 0.144.1's
    /// `context_fragments::matches_marked_text`: outer whitespace is ignored,
    /// marker case is ASCII-insensitive, and no particular separator between a
    /// marker and its body is required.
    fn is_terminal_environment_context(content: &str) -> bool {
        const OPEN: &str = "<environment_context>";
        const CLOSE: &str = "</environment_context>";

        let content = content.trim_start();
        let starts_with_marker = content
            .get(..OPEN.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(OPEN));
        let content = content.trim_end();
        let ends_with_marker = content
            .get(content.len().saturating_sub(CLOSE.len())..)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(CLOSE));
        starts_with_marker && ends_with_marker
    }

    fn response_item_text_from_value(value: &serde_json::Value) -> Option<String> {
        match value {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(items) => {
                let text = items
                    .iter()
                    .filter_map(|item| {
                        item.get("text")
                            .or_else(|| item.get("thinking"))
                            .or_else(|| item.get("content"))
                            .and_then(|value| value.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty()).then_some(text)
            }
            _ => None,
        }
    }

    /// Convert a CodexRolloutItem into a SessionEntryType.
    ///
    /// Note: `LocalShellCall` is handled specially in `project_entry()` to emit
    /// both `ToolUse` and `ToolResult` events when output is present. This
    /// method is only used for `LocalShellCall` when called from contexts
    /// other than `project_entry()`.
    fn convert_entry_type(item: &CodexRolloutItem) -> SessionEntryType {
        match item {
            CodexRolloutItem::SessionMeta { payload } => SessionEntryType::SessionHeader {
                session_id: payload.meta.id.clone(),
                cwd: payload.meta.cwd.clone(),
                metadata: serde_json::json!({
                    "originator": payload.meta.originator,
                    "cli_version": payload.meta.cli_version,
                    "git": payload.git,
                }),
            },

            CodexRolloutItem::ResponseItem { payload } => serde_json::to_value(payload)
                .ok()
                .and_then(|payload| Self::response_item_entry_type(&payload).ok())
                .unwrap_or_else(|| SessionEntryType::Unknown {
                    description: "Codex response_item without conversation content".into(),
                }),

            CodexRolloutItem::Message { payload } => Self::convert_message_entry(payload),

            CodexRolloutItem::LocalShellCall { payload } => SessionEntryType::ToolUse {
                tool_name: "Bash".to_string(),
                tool_id: Some(payload.call_id.clone()),
                args: serde_json::json!({
                    "command": payload.action.command,
                    "cwd": payload.action.cwd,
                    "status": payload.status,
                }),
            },

            CodexRolloutItem::FunctionCall { payload } => {
                // Parse the arguments JSON string
                let args: serde_json::Value = serde_json::from_str(&payload.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"raw": payload.arguments}));

                // TODO: Codex sub-agent detection. Codex sub-agents operate at the API
                // level — the CLI spawns parallel agents that make separate API calls.
                // The rollout JSONL does not have an explicit sub-agent marker. To detect
                // sub-agents, we would need to inspect the conversation structure (e.g.,
                // detecting fresh system prompts mid-conversation, or function_call entries
                // that spawn agents). For now, sub_agent_id remains None for Codex entries.

                SessionEntryType::ToolUse {
                    tool_name: payload.name.clone(),
                    tool_id: Some(payload.call_id.clone()),
                    args,
                }
            }

            CodexRolloutItem::FunctionCallOutput { payload } => SessionEntryType::ToolResult {
                tool_id: payload.call_id.clone(),
                content: payload.output.clone(),
                is_error: false,
            },

            CodexRolloutItem::EventMsg { payload } => SessionEntryType::Unknown {
                description: format!(
                    "Event: {} (level: {})",
                    payload
                        .message
                        .as_deref()
                        .or(payload.text.as_deref())
                        .or(payload.kind.as_deref())
                        .unwrap_or_default(),
                    payload.level.as_deref().unwrap_or("info")
                ),
            },
        }
    }

    /// Convert a CodexMessagePayload into a SessionEntryType.
    ///
    /// Handles both user and assistant messages, including content blocks
    /// with text, thinking, and tool_result types.
    fn convert_message_entry(payload: &CodexMessagePayload) -> SessionEntryType {
        // Extract text content from message blocks
        let (content, is_thinking) = Self::extract_message_content(&payload.content);

        if payload.role == "user" {
            SessionEntryType::UserMessage { content }
        } else {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            }
        }
    }

    /// Extract text content from Codex content blocks.
    ///
    /// Returns (content, is_thinking) tuple.
    fn extract_message_content(blocks: &[CodexContentBlock]) -> (String, bool) {
        let mut texts = Vec::new();
        let mut is_thinking = false;

        for block in blocks {
            match block {
                CodexContentBlock::Text { text } => {
                    texts.push(text.clone());
                }
                CodexContentBlock::Thinking { thinking } => {
                    texts.push(thinking.clone());
                    is_thinking = true;
                }
            }
        }

        (texts.join("\n"), is_thinking)
    }

    /// Watch the file and emit events on the channel.
    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        parse_failures: Arc<EntryParseFailures>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        mode: WatchMode,
    ) {
        let WatchMode {
            start_from_end,
            read_pause,
        } = mode;
        let mut parser = CodexSessionEventParser::new(0);
        let mut buffer = vec![0u8; 8192];

        // Wait for file to exist
        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            match File::open(&session_path).await {
                Ok(f) => {
                    break f;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "CodexSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "CodexSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        // Seek to end if requested
        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
                debug!("CodexSessionWatcher: Starting from end at offset {}", pos);
            }
        }

        // Main watch loop
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            let current_offset = offset.load(Ordering::Relaxed);
            if current_offset > 0 && !read_pause.is_zero() {
                tokio::time::sleep(read_pause).await;
            }
            if let Err(e) = file.seek(SeekFrom::Start(current_offset)).await {
                warn!("CodexSessionWatcher: Error seeking: {}", e);
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    match reopen_session_file_if_size_changed(&session_path, current_offset).await {
                        Ok(Some((reopened, resume_offset))) => {
                            file = reopened;
                            offset.store(resume_offset, Ordering::Relaxed);
                            parser.reset(resume_offset);
                            debug!(
                                "CodexSessionWatcher: Reopened changed session file at offset {}",
                                resume_offset
                            );
                            continue;
                        }
                        Ok(None) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => warn!(
                            "CodexSessionWatcher: Error checking session file at EOF: {} - {}",
                            session_path.display(),
                            error
                        ),
                    }
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    trace!(
                        "CodexSessionWatcher: Read {} bytes at offset {}",
                        bytes_read, current_offset
                    );

                    for parsed in parser.parse_new_content(data) {
                        match parsed {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                parse_failures.record("CodexSessionWatcher", e.offset(), &e);
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("CodexSessionWatcher: Error reading file: {}", e);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    // Check for file truncation
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("CodexSessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

                            if let Ok(f) = File::open(&session_path).await {
                                file = f;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for CodexSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for CodexSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Codex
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

        let session_path = self.session_path.clone();
        let running = self.running.clone();
        let offset = self.offset.clone();
        let parse_failures = self.parse_failures.clone();
        let read_pause = self.read_pause;

        tokio::spawn(async move {
            Self::watch_loop(
                session_path,
                running,
                offset,
                parse_failures,
                event_tx,
                shutdown_rx,
                WatchMode {
                    start_from_end,
                    read_pause,
                },
            )
            .await;
        });

        debug!(
            "CodexSessionWatcher: Started watching {}",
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
            "CodexSessionWatcher: Stopped watching {}",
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
    use std::fs::OpenOptions;
    use std::io::Write as _;

    use super::*;
    use anyhow::{Context, Result};
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Duration, timeout};

    struct PersistentTestLog {
        path: PathBuf,
    }

    impl PersistentTestLog {
        fn new(name: &str) -> Result<Self> {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/codex-session-watcher");
            std::fs::create_dir_all(&directory).with_context(|| {
                format!("create persistent log directory {}", directory.display())
            })?;
            let path = directory.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                Uuid::new_v4()
            ));
            std::fs::write(&path, "Codex watcher regression log\n")
                .with_context(|| format!("create persistent test log {}", path.display()))?;
            Ok(Self { path })
        }

        fn note(&self, message: impl AsRef<str>) -> Result<()> {
            let mut file = OpenOptions::new()
                .append(true)
                .open(&self.path)
                .with_context(|| format!("open persistent test log {}", self.path.display()))?;
            writeln!(file, "{}", message.as_ref())?;
            Ok(())
        }

        fn hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({} bytes)", self.path.display(), size)
        }
    }

    /// Helper to create a Codex session_meta header.
    fn make_session_meta() -> String {
        r#"{"timestamp":"2025-01-15T12:00:00.000Z","type":"session_meta","payload":{"meta":{"id":"test-session-001","timestamp":"2025-01-15T12:00:00.000Z","cwd":"/workspace","originator":"codex-cli","cli_version":"0.1.0"},"git":{"branch":"main"}}}"#.to_string()
    }

    /// Helper to create a Codex message entry.
    fn make_message(role: &str, content: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:01.000Z","type":"message","payload":{{"role":"{}","content":[{{"type":"text","text":"{}"}}]}}}}"#,
            role, content
        )
    }

    /// Helper to create a Codex thinking message.
    fn make_thinking_message(content: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:01.000Z","type":"message","payload":{{"role":"assistant","content":[{{"type":"thinking","thinking":"{}"}}]}}}}"#,
            content
        )
    }

    /// Helper to create a Codex local_shell_call entry with output.
    fn make_shell_call(command: &str, output: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_abc123","status":"completed","action":{{"command":"{}","cwd":"/workspace"}},"output":"{}"}}}}"#,
            command, output
        )
    }

    /// Helper to create a Codex local_shell_call entry without output (in_progress status).
    fn make_shell_call_no_output(command: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_xyz789","status":"in_progress","action":{{"command":"{}","cwd":"/workspace"}}}}}}"#,
            command
        )
    }

    /// Helper to create a completed Codex local_shell_call entry without output.
    fn make_completed_shell_call_no_output(command: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_quiet123","status":"completed","action":{{"command":"{}","cwd":"/workspace"}}}}}}"#,
            command
        )
    }

    /// Helper to create a Codex local_shell_call entry with failed status.
    fn make_shell_call_failed(command: &str, error_output: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_err456","status":"failed","action":{{"command":"{}","cwd":"/workspace"}},"output":"{}"}}}}"#,
            command, error_output
        )
    }

    /// Helper to create a Codex function_call entry.
    fn make_function_call(name: &str, args: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:03.000Z","type":"function_call","payload":{{"name":"{}","arguments":"{}","call_id":"call_def456"}}}}"#,
            name,
            args.replace('"', r#"\""#)
        )
    }

    fn make_response_item_function_call(name: &str, args: &str) -> String {
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": name,
                "arguments": args,
                "call_id": "call_response_item"
            }
        })
        .to_string()
    }

    // ========================================================================
    // Basic Tests
    // ========================================================================

    #[test]
    fn codex_native_task_complete_is_preserved_for_turn_tracking() {
        let log =
            std::env::temp_dir().join(format!("codex-task-complete-{}.log", uuid::Uuid::new_v4()));
        let mut parser = CodexSessionEventParser::new(0);
        let raw = b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n";
        let events = parser.parse_new_content(raw);
        std::fs::write(&log, format!("{events:?}")).unwrap();
        assert_eq!(events.len(), 1, "{}", log.display());
        let event = events[0].as_ref().unwrap();
        assert_eq!(
            event.len(),
            1,
            "task_complete must not be discarded: {}",
            log.display()
        );
        assert!(event[0].raw_json.as_deref().unwrap().contains("task_complete"));
    }

    #[test]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/test.rollout.jsonl");
        let watcher = CodexSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Codex);
        assert!(!watcher.is_running());
    }

    #[test]
    fn test_parse_session_meta() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_session_meta();

        let events = watcher.parse_entry(0, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "SessionMeta should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "test-session-001");
                assert_eq!(cwd, "/workspace");
                assert!(metadata.get("cli_version").is_some());
            }
            _ => panic!("Expected SessionHeader, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_current_flat_session_meta() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "session_meta",
            "payload": {
                "id": "019e0000-0000-7000-8000",
                "timestamp": "2026-05-07T02:15:00.000Z",
                "cwd": "/workspace",
                "originator": "codex-tui",
                "cli_version": "0.125.0"
            }
        })
        .to_string();

        let events = watcher.parse_entry(0, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "019e0000-0000-7000-8000");
                assert_eq!(cwd, "/workspace");
                assert_eq!(metadata["originator"], "codex-tui");
            }
            _ => panic!("Expected SessionHeader, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    fn test_parse_current_non_evidence_records_are_skipped() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));

        for record_type in ["turn_context", "event_msg", "compacted"] {
            let json = serde_json::json!({
                "timestamp": "2026-05-07T02:15:00.000Z",
                "type": record_type,
                "payload": { "type": "task_started" }
            })
            .to_string();
            let events = watcher.parse_entry(0, &json).expect("Should parse");
            assert!(events.is_empty(), "{record_type} should not emit evidence");
        }
    }

    /// Codex 0.153.3 writes token accounting after model responses. It must not
    /// interrupt projection of the following semantic record. A Codex record of
    /// a type the reader does not know is handed on as one `Unknown` event with
    /// its raw line, at its exact offset, never refused (FSA2 class 1: Codex
    /// keeps adding record types, and a refusal lost the record from the
    /// import); see `test_a_line_without_the_codex_envelope_is_still_refused`.
    #[test]
    fn test_token_usage_record_is_nonsemantic_and_unknown_types_are_handed_on() -> Result<()> {
        const START_OFFSET: u64 = 317;
        const TOKEN_USAGE: &str = r#"{"timestamp":"2026-09-10T07:56:27.528Z","ordinal":12,"type":"token_usage_record","payload":{"thread_id":"01a08a51-432f-7aa2-8637-5e807d49c21d","turn_id":"01a08a51-593e-7c10-ad30-be3a31cb840b","session_id":"01a08a51-432f-7aa2-8637-5e807d49c21d","root_turn_id":"01a08a51-593e-7c10-ad30-be3a31cb840b","response_id":"resp_0e82489334da7e69016aa262a7469887d2988e1609278126b1","usage":{"input_tokens":17508,"cached_input_tokens":10880,"cache_write_input_tokens":0,"output_tokens":46,"reasoning_output_tokens":0,"total_tokens":17554},"turn_token_usage":{"input_tokens":17508,"cached_input_tokens":10880,"cache_write_input_tokens":0,"output_tokens":46,"reasoning_output_tokens":0,"total_tokens":17554},"thread_token_usage":{"input_tokens":17508,"cached_input_tokens":10880,"cache_write_input_tokens":0,"output_tokens":46,"reasoning_output_tokens":0,"total_tokens":17554}}}"#;
        const SEMANTIC: &str = r#"{"timestamp":"2026-09-10T07:56:35.176Z","ordinal":21,"type":"response_item","payload":{"type":"message","id":"msg_0e82489334da7e69016aa262b240a487d28852d34a09c17c77","role":"assistant","content":[{"type":"output_text","text":"I’ll run a harmless command that prints the current directory and system information."}],"phase":"commentary","internal_chat_message_metadata_passthrough":{"turn_id":"01a08a51-7f47-7632-bf5f-8feca1809f76","create_time":1789026992.756362,"content_item_kinds":["unknown"]}}}"#;
        const UNKNOWN: &str = r#"{"timestamp":"2026-09-10T07:56:35.177Z","ordinal":22,"type":"arbitrary_runtime_record","payload":{"opaque":true}}"#;

        let log = PersistentTestLog::new("token-usage-record-classification")?;
        let semantic_offset = START_OFFSET + TOKEN_USAGE.len() as u64 + 2;
        let unknown_offset = semantic_offset + SEMANTIC.len() as u64 + 1;
        let stream = format!("{TOKEN_USAGE}\r\n{SEMANTIC}\n{UNKNOWN}\r\n");
        let physical_end = START_OFFSET + stream.len() as u64;
        let mut parser = CodexSessionEventParser::new(START_OFFSET);
        let projected = parser.parse_new_content(stream.as_bytes());
        log.note(format!(
            "start_offset={START_OFFSET}\nsemantic_offset={semantic_offset}\n\
             unknown_offset={unknown_offset}\nphysical_end={physical_end}\n\
             token_usage={TOKEN_USAGE}\nsemantic={SEMANTIC}\nunknown={UNKNOWN}\n\
             projected={projected:#?}"
        ))?;

        anyhow::ensure!(
            projected.len() == 3,
            "expected one projection result per framed record; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(&projected[0], Ok(events) if events.is_empty()),
            "token_usage_record did not project to an empty successful batch; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                &projected[1],
                Ok(events) if matches!(
                    events.as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::AgentMessage { content, is_thinking: false },
                        file_offset,
                        raw_json: Some(raw_json),
                        ..
                    }] if content
                        == "I’ll run a harmless command that prints the current directory and system information."
                        && *file_offset == semantic_offset
                        && raw_json == SEMANTIC
                )
            ),
            "semantic record after token usage was not projected exactly; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                &projected[2],
                Ok(events) if matches!(
                    events.as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::Unknown { description },
                        file_offset,
                        raw_json: Some(raw_json),
                        ..
                    }] if description.contains("arbitrary_runtime_record")
                        && *file_offset == unknown_offset
                        && raw_json == UNKNOWN
                )
            ),
            "an unknown record type was not handed on at its exact offset; {}",
            log.hint()
        );
        anyhow::ensure!(
            parser.offset() == physical_end && !parser.has_partial_record(),
            "framing state did not consume the complete CRLF/LF stream; {}",
            log.hint()
        );

        log.note("result=ok")?;
        Ok(())
    }

    #[test]
    fn test_parse_user_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_message("user", "Hello, Codex!");

        let events = watcher.parse_entry(100, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "User message should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, Codex!");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_assistant_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_message("assistant", "I'll help you!");

        let events = watcher.parse_entry(100, &json).expect("Should parse");
        assert_eq!(
            events.len(),
            1,
            "Assistant message should produce one event"
        );
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "I'll help you!");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_thinking_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_thinking_message("Let me think...");

        let events = watcher.parse_entry(100, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "Thinking message should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "Let me think...");
                assert!(is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_shell_call_with_output_emits_both_events() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_shell_call("ls -la", "file1.txt\\nfile2.txt");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        // LocalShellCall with output should produce two events: ToolUse and ToolResult
        assert_eq!(
            events.len(),
            2,
            "LocalShellCall with output should produce two events"
        );

        // First event: ToolUse
        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_id, &Some("call_abc123".to_string()));
                assert_eq!(args.get("command").unwrap(), "ls -la");
            }
            _ => panic!(
                "Expected ToolUse as first event, got {:?}",
                events[0].entry_type
            ),
        }

        // Second event: ToolResult
        match &events[1].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_abc123");
                assert!(content.contains("file1.txt"));
                assert!(!is_error, "Status 'completed' should not be an error");
            }
            _ => panic!(
                "Expected ToolResult as second event, got {:?}",
                events[1].entry_type
            ),
        }
    }

    #[test]
    fn test_parse_shell_call_without_output_emits_only_tool_use() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_shell_call_no_output("ls -la");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        // LocalShellCall without output should produce only one event: ToolUse
        assert_eq!(
            events.len(),
            1,
            "LocalShellCall without output should produce one event"
        );

        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_id, &Some("call_xyz789".to_string()));
                assert_eq!(args.get("command").unwrap(), "ls -la");
                assert_eq!(args.get("status").unwrap(), "in_progress");
            }
            _ => panic!("Expected ToolUse, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    fn test_parse_completed_shell_call_without_output_emits_tool_result() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_completed_shell_call_no_output("python3 -c 'pass'");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        assert_eq!(
            events.len(),
            2,
            "completed LocalShellCall without output should close with ToolResult"
        );

        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_id, &Some("call_quiet123".to_string()));
                assert_eq!(args.get("status").unwrap(), "completed");
            }
            _ => panic!(
                "Expected ToolUse as first event, got {:?}",
                events[0].entry_type
            ),
        }

        match &events[1].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_quiet123");
                assert!(
                    content.is_empty(),
                    "quiet completed calls should preserve empty output"
                );
                assert!(!is_error, "completed status should not be an error");
            }
            _ => panic!(
                "Expected ToolResult as second event, got {:?}",
                events[1].entry_type
            ),
        }
    }

    #[test]
    fn test_parse_shell_call_failed_emits_error_tool_result() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_shell_call_failed("cat /nonexistent", "No such file or directory");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        // LocalShellCall with output (even failed) should produce two events
        assert_eq!(
            events.len(),
            2,
            "Failed LocalShellCall with output should produce two events"
        );

        // First event: ToolUse
        match &events[0].entry_type {
            SessionEntryType::ToolUse { tool_name, .. } => {
                assert_eq!(tool_name, "Bash");
            }
            _ => panic!("Expected ToolUse as first event"),
        }

        // Second event: ToolResult with is_error = true
        match &events[1].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_err456");
                assert!(content.contains("No such file or directory"));
                assert!(*is_error, "Failed status should produce is_error = true");
            }
            _ => panic!(
                "Expected ToolResult as second event, got {:?}",
                events[1].entry_type
            ),
        }
    }

    #[test]
    fn test_parse_function_call() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_function_call("Read", r#"{"path": "test.txt"}"#);

        let events = watcher.parse_entry(300, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "FunctionCall should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Read");
                assert_eq!(tool_id, &Some("call_def456".to_string()));
                assert!(args.get("path").is_some());
            }
            _ => panic!("Expected ToolUse, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_response_item_user_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "Create a validation module" }
                ]
            }
        })
        .to_string();

        let events = watcher.parse_entry(400, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Create a validation module");
            }
            _ => panic!("Expected UserMessage, got {:?}", events[0].entry_type),
        }
    }

    /// Current Codex writes synthesized instruction, environment, and world
    /// state records around the real user prompt. Only the semantic
    /// user/assistant pair belongs in an AHR.
    #[test]
    fn test_parse_current_response_item_semantic_sequence() -> Result<()> {
        let log = PersistentTestLog::new("current-response-item-semantic-sequence")?;
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let records = [
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "developer",
                    "content": [
                        { "type": "input_text", "text": "<permissions instructions>synthetic</permissions instructions>" },
                        { "type": "input_text", "text": "<skills_instructions>synthetic</skills_instructions>" }
                    ]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.001Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": "<environment_context>\n  <cwd>/isolated/workspace</cwd>\n  <shell>zsh</shell>\n  <current_date>2026-08-16</current_date>\n</environment_context>"
                    }]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.002Z",
                "type": "world_state",
                "payload": {
                    "turn_id": "turn-019e",
                    "cwd": "/isolated/workspace",
                    "approval_policy": "never",
                    "sandbox_policy": { "type": "danger-full-access" }
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.003Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "What is 2+2?" }]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.004Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "The answer is 4." }]
                }
            }),
        ];

        let parsed_result = records
            .iter()
            .enumerate()
            .map(|(index, record)| watcher.parse_entry(index as u64, &record.to_string()))
            .collect::<SessionWatcherResult<Vec<_>>>();
        log.note(format!(
            "records={records:#?}\nparsed_result={parsed_result:#?}"
        ))?;
        let parsed = parsed_result.with_context(|| {
            format!("parse current Codex response-item sequence; {}", log.hint())
        })?;

        anyhow::ensure!(
            parsed[0].is_empty() && parsed[1].is_empty() && parsed[2].is_empty(),
            "synthetic Codex instructions/context/state became AHR evidence; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                parsed[3].as_slice(),
                [SessionFileEvent {
                    entry_type: SessionEntryType::UserMessage { content },
                    ..
                }] if content == "What is 2+2?"
            ),
            "real Codex user message was not preserved; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                parsed[4].as_slice(),
                [SessionFileEvent {
                    entry_type: SessionEntryType::AgentMessage { content, is_thinking },
                    ..
                }] if content == "The answer is 4." && !is_thinking
            ),
            "real Codex assistant message was not preserved; {}",
            log.hint()
        );

        let envelope_variants = [
            "<environment_context></environment_context>",
            "  <ENVIRONMENT_CONTEXT><cwd>C:\\\\work</cwd></ENVIRONMENT_CONTEXT>\r\n",
            "\t<environment_context>\r\n<cwd>/tmp</cwd>\r\n</environment_context>  ",
        ];
        for (index, content) in envelope_variants.iter().enumerate() {
            let record = serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.004Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": content }]
                }
            });
            let events = watcher.parse_entry(10 + index as u64, &record.to_string())?;
            log.note(format!("envelope_variant={content:?}\nevents={events:#?}"))?;
            anyhow::ensure!(
                events.is_empty(),
                "complete Codex environment envelope variant became AHR evidence; {}",
                log.hint()
            );
        }

        let ordinary_mentions = [
            "Please explain <environment_context> in this prompt.",
            "<environment_context>this is deliberately incomplete",
            "</environment_context>",
            "<environment_context><cwd>/tmp</cwd>",
            "prefix <environment_context>x</environment_context>",
            "<environment_context>x</environment_context> suffix",
        ];
        for (index, content) in ordinary_mentions.iter().enumerate() {
            let record = serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.005Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": content }]
                }
            });
            let events = watcher.parse_entry(20 + index as u64, &record.to_string())?;
            log.note(format!("ordinary_mention={content:?}\nevents={events:#?}"))?;
            anyhow::ensure!(
                matches!(
                    events.as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::UserMessage { content: parsed },
                        ..
                    }] if parsed == content
                ),
                "ordinary environment-context mention was suppressed; {}",
                log.hint()
            );
        }
        log.note("result=ok")?;
        Ok(())
    }

    #[test]
    fn test_parse_response_item_function_call() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_response_item_function_call(
            "exec_command",
            r#"{"cmd":"sed -n '1,80p' src/config.rs"}"#,
        );

        let events = watcher.parse_entry(500, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "exec_command");
                assert_eq!(tool_id, &Some("call_response_item".to_string()));
                assert_eq!(
                    args.get("cmd").and_then(|value| value.as_str()),
                    Some("sed -n '1,80p' src/config.rs")
                );
            }
            _ => panic!("Expected ToolUse, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    fn test_parse_response_item_function_call_output() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_response_item",
                "output": "config contents"
            }
        })
        .to_string();

        let events = watcher.parse_entry(600, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_response_item");
                assert_eq!(content, "config contents");
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult, got {:?}", events[0].entry_type),
        }
    }

    /// A synthetic rollout in the pre-`session_meta` format Codex wrote from
    /// May to September 2025 (FSA2m class M1): an untyped `SessionMeta`
    /// header, `record_type: "state"` snapshots, and bare `ResponseItem`
    /// lines with no `timestamp`/`type`/`payload` envelope. See
    /// `docs/research/Codex-Session-File-Format.md` § "Legacy rollouts".
    const LEGACY_ROLLOUT_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/legacy-pre-session-meta.jsonl");

    /// Every line of a legacy rollout projects; the header supplies the
    /// session id and start time, bare items convert like their
    /// `response_item` counterparts, and state snapshots produce nothing.
    #[test]
    fn test_parse_legacy_pre_session_meta_rollout() -> Result<()> {
        let log = PersistentTestLog::new("legacy-pre-session-meta")?;
        let mut parser = CodexSessionEventParser::new(0);
        let projected = parser.parse_new_content(LEGACY_ROLLOUT_FIXTURE.as_bytes());
        log.note(format!("{projected:#?}"))?;
        let lines: Vec<&str> =
            LEGACY_ROLLOUT_FIXTURE.lines().filter(|line| !line.trim().is_empty()).collect();
        assert_eq!(
            projected.len(),
            lines.len(),
            "one result per record; {}",
            log.hint()
        );

        let mut per_line = Vec::new();
        for (index, result) in projected.into_iter().enumerate() {
            match result {
                Ok(events) => per_line.push(events),
                Err(error) => panic!("line {} was refused: {error}; {}", index + 1, log.hint()),
            }
        }

        // Header: the session id and the start time come from it, and its git
        // state is kept as session metadata.
        let [header] = per_line[0].as_slice() else {
            panic!("the header projects to one event; {}", log.hint());
        };
        match &header.entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "0b0e2f8e-1111-4111-8111-00000000c0de");
                assert_eq!(cwd, "", "a legacy header records no cwd; {}", log.hint());
                assert_eq!(metadata["git"]["branch"], "main", "{}", log.hint());
                assert_eq!(metadata["timestamp"], "2025-07-01T10:00:00.000Z");
            }
            other => panic!("expected SessionHeader, got {other:?}; {}", log.hint()),
        }
        assert_eq!(
            header.detected_at.to_rfc3339(),
            "2025-07-01T10:00:00+00:00",
            "the header's timestamp is the session's start; {}",
            log.hint()
        );
        // Only `state` snapshots are known; another untyped record is refused,
        // never silently dropped.
        assert!(
            CodexSessionWatcher::project_entry(0, r#"{"record_type":"checkpoint"}"#).is_err(),
            "unknown record_type must be refused; {}",
            log.hint()
        );

        // `record_type: "state"` snapshots carry no conversation.
        for state_line in [1, 3, 13] {
            assert!(
                per_line[state_line].is_empty(),
                "state line {} produced events; {}",
                state_line + 1,
                log.hint()
            );
        }
        // A reasoning item with only `encrypted_content` has no readable text.
        assert!(per_line[7].is_empty(), "{}", log.hint());

        let single = |index: usize| -> &SessionEntryType {
            let [event] = per_line[index].as_slice() else {
                panic!("line {} projects to one event; {}", index + 1, log.hint());
            };
            assert!(event.raw_json.is_some(), "raw record kept; {}", log.hint());
            &event.entry_type
        };
        assert_eq!(
            single(2),
            &SessionEntryType::UserMessage {
                content: "List the files.".into()
            }
        );
        assert_eq!(
            single(4),
            &SessionEntryType::AgentMessage {
                content: "Listing the directory.".into(),
                is_thinking: true,
            }
        );
        assert_eq!(
            single(5),
            &SessionEntryType::ToolUse {
                tool_name: "shell".into(),
                tool_id: Some("call_0001".into()),
                args: serde_json::json!({"command": ["ls"]}),
            }
        );
        assert_eq!(
            single(6),
            &SessionEntryType::ToolResult {
                tool_id: "call_0001".into(),
                content: r#"{"output":"a.txt\n","metadata":{"exit_code":0}}"#.into(),
                is_error: false,
            }
        );
        // `local_shell_call`'s command is an argv array and its directory is
        // `working_directory`; the result arrives as a `function_call_output`.
        assert_eq!(
            single(8),
            &SessionEntryType::ToolUse {
                tool_name: "Bash".into(),
                tool_id: Some("call_0002".into()),
                args: serde_json::json!({
                    "command": "cat 'a b.txt'",
                    "cwd": "/workspace",
                    "status": "completed",
                }),
            }
        );
        assert_eq!(
            single(9),
            &SessionEntryType::ToolResult {
                tool_id: "call_0002".into(),
                content: "hello".into(),
                is_error: false,
            }
        );
        // Freeform tool calls (`custom_tool_call`, August 2025) are projected
        // by the same code as their `response_item` form, whatever that is;
        // here it only matters that they are not refused or dropped.
        single(10);
        single(11);
        assert_eq!(
            single(12),
            &SessionEntryType::AgentMessage {
                content: "The directory holds a.txt.".into(),
                is_thinking: false,
            }
        );
        Ok(())
    }

    // ========================================================================
    // FSA2 round B: Codex record shapes the fleet audit found (classes 1, 6
    // and 7 of FSA1's "Failure classes"). Every fixture is synthetic, written
    // from the record shapes in Codex's source at the named release tags; see
    // docs/research/Codex-Session-File-Format.md § "Records that convert to
    // no event".
    // ========================================================================

    /// Class 1: inter-agent metadata, in the Codex 0.156–0.162 shape (with
    /// `ordinal`) and the 0.144–0.153 shape (without), each before the
    /// `response_item/agent_message` that carries the inter-agent message.
    const INTER_AGENT_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/inter-agent-communication.jsonl");
    /// Class 6, Codex 0.128.0–0.137.0: plain `response_item` user messages,
    /// `event_msg/user_message` with `images`, `local_images`, `text_elements`.
    const USER_PROMPT_0_137_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-prompt-0.137.jsonl");
    /// Class 6, Codex 0.142.3–0.144.1: the user message gains
    /// `internal_chat_message_metadata_passthrough`; a prompt with an image.
    const USER_PROMPT_0_144_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-prompt-0.144.jsonl");
    /// Class 6, Codex 0.153.3: the user message gains `id`, the event gains
    /// `local_audio`; an image-only prompt, whose event has an empty message.
    const USER_PROMPT_0_153_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-prompt-0.153.jsonl");
    /// Class 7: a Codex `0.0.0` rollout's `<environment_context>` message and
    /// an empty user message, then a real prompt; and the 0.159.2 shape with
    /// the top-level `metadata` object, both an environment update and a
    /// prompt.
    const USER_CONTEXT_AND_EMPTY_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-message-context-and-empty.jsonl");

    /// Project `fixture` through the production parser, failing on any
    /// refused record, and return each line's events.
    fn project_fixture(
        log: &PersistentTestLog,
        fixture: &str,
    ) -> Result<Vec<Vec<SessionFileEvent>>> {
        let mut parser = CodexSessionEventParser::new(0);
        let projected = parser.parse_new_content(fixture.as_bytes());
        log.note(format!("{projected:#?}"))?;
        let lines = fixture.lines().filter(|line| !line.trim().is_empty()).count();
        anyhow::ensure!(
            projected.len() == lines,
            "one result per record; {}",
            log.hint()
        );
        projected
            .into_iter()
            .enumerate()
            .map(|(index, result)| {
                result.map_err(|error| {
                    anyhow::anyhow!("line {} was refused: {error}; {}", index + 1, log.hint())
                })
            })
            .collect()
    }

    /// The [`CodexNoEventReason`] of each line of `fixture`.
    fn no_event_reasons(fixture: &str) -> Result<Vec<Option<CodexNoEventReason>>> {
        fixture
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let record: serde_json::Value =
                    serde_json::from_str(line).context("fixture line is JSON")?;
                Ok(CodexSessionWatcher::no_event_reason(&record))
            })
            .collect()
    }

    /// A line without the Codex `type` + `payload` envelope is not a Codex
    /// record of an unknown type; it is not what the parser expects and is
    /// still refused (Native-Session-Migration.md R2), as are known types
    /// that do not deserialize.
    #[test]
    fn test_a_line_without_the_codex_envelope_is_still_refused() {
        for line in [
            r#"{"type":"user","message":{"role":"user","content":"hello"}}"#,
            r#"{"type":"function_call","payload":{"name":5}}"#,
            r#"{"id":5}"#,
        ] {
            assert!(
                CodexSessionWatcher::project_entry(0, line).is_err(),
                "{line} was not refused"
            );
            let record: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                CodexSessionWatcher::no_event_reason(&record),
                None,
                "{line}"
            );
        }
    }

    /// The `UserMessage` contents of `per_line`, in file order.
    fn user_messages(per_line: &[Vec<SessionFileEvent>]) -> Vec<String> {
        per_line
            .iter()
            .flatten()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    /// Class 1: Codex 0.144.1–0.162.1 write `inter_agent_communication_metadata`
    /// before each inter-agent message. It was the fleet's only record-level
    /// parse failure: the record fell through to `CodexRolloutLine`, which has
    /// no such variant. It must read, as no event (it carries one boolean and
    /// no conversation), and the records around it must still convert.
    #[test]
    fn class1_inter_agent_communication_metadata_is_read() -> Result<()> {
        let log = PersistentTestLog::new("class1-inter-agent-metadata")?;
        let per_line = project_fixture(&log, INTER_AGENT_FIXTURE)?;
        let reasons = no_event_reasons(INTER_AGENT_FIXTURE)?;
        log.note(format!("reasons={reasons:?}"))?;
        for metadata_line in [2, 4] {
            anyhow::ensure!(
                per_line[metadata_line].is_empty(),
                "line {} (metadata) produced events; {}",
                metadata_line + 1,
                log.hint()
            );
            anyhow::ensure!(
                reasons[metadata_line] == Some(CodexNoEventReason::InterAgentMetadata),
                "line {} is skipped as inter-agent metadata; {}",
                metadata_line + 1,
                log.hint()
            );
        }
        anyhow::ensure!(
            user_messages(&per_line) == ["Ask the child agent to list the files."],
            "the prompt converts; {}",
            log.hint()
        );
        // The inter-agent messages themselves are not refused either.
        for message_line in [3, 5] {
            anyhow::ensure!(
                per_line[message_line].len() == 1 && per_line[message_line][0].raw_json.is_some(),
                "line {} is handed on with its raw record; {}",
                message_line + 1,
                log.hint()
            );
        }
        anyhow::ensure!(
            matches!(
                per_line[6].as_slice(),
                [SessionFileEvent { entry_type: SessionEntryType::AgentMessage { content, is_thinking: false }, .. }]
                    if content == "The child found a.txt."
            ),
            "the answer after the metadata converts; {}",
            log.hint()
        );
        Ok(())
    }

    /// Class 6: in every Codex version the fleet holds, a prompt is persisted
    /// twice: first as a `response_item` user message (the model history,
    /// what Codex replays on resume), then as `event_msg/user_message` (the
    /// UI copy, `record_user_prompt_and_emit_turn_item` in
    /// `codex-rs/core/src/session/mod.rs` at rust-v0.128.0 through
    /// rust-v0.153.3). Each prompt must yield exactly one `UserMessage`, from
    /// the response item; converting the event too would duplicate it.
    #[test]
    fn class6_each_prompt_converts_once_in_every_version_shape() -> Result<()> {
        for (shape, fixture, prompts, skipped) in [
            (
                "0.137",
                USER_PROMPT_0_137_FIXTURE,
                &["List the files.", "Show a.txt."][..],
                &[
                    (4, CodexNoEventReason::UserMessageEvent),
                    (6, CodexNoEventReason::UiEvent),
                    (8, CodexNoEventReason::UserMessageEvent),
                ][..],
            ),
            (
                "0.144",
                USER_PROMPT_0_144_FIXTURE,
                &["List the files.", "Describe this image."][..],
                &[
                    (3, CodexNoEventReason::UserMessageEvent),
                    (6, CodexNoEventReason::UserMessageEvent),
                ][..],
            ),
            (
                "0.153",
                USER_PROMPT_0_153_FIXTURE,
                &["List the files."][..],
                // The image-only prompt has no text: neither its response
                // item nor its event converts.
                &[
                    (2, CodexNoEventReason::UserMessageEvent),
                    (4, CodexNoEventReason::EmptyContent),
                    (5, CodexNoEventReason::EmptyContent),
                ][..],
            ),
        ] {
            let log = PersistentTestLog::new(&format!("class6-user-prompt-{shape}"))?;
            let per_line = project_fixture(&log, fixture)?;
            let reasons = no_event_reasons(fixture)?;
            log.note(format!("reasons={reasons:?}"))?;
            anyhow::ensure!(
                user_messages(&per_line) == prompts,
                "{shape}: each prompt converts exactly once; {}",
                log.hint()
            );
            for &(line, reason) in skipped {
                anyhow::ensure!(
                    per_line[line].is_empty() && reasons[line] == Some(reason),
                    "{shape}: line {} is not skipped as {reason:?}; {}",
                    line + 1,
                    log.hint()
                );
            }
        }
        Ok(())
    }

    /// Class 7: a `response_item` user message that yields no event is
    /// Codex's own `<environment_context>` block or a message without text,
    /// never a prompt. Both cases, in the Codex 0.0.0 shape and the 0.159.2
    /// shape with the top-level `metadata` object, next to real prompts of
    /// the same shapes, which convert.
    #[test]
    fn class7_only_context_and_empty_user_messages_yield_no_event() -> Result<()> {
        let log = PersistentTestLog::new("class7-context-and-empty")?;
        let per_line = project_fixture(&log, USER_CONTEXT_AND_EMPTY_FIXTURE)?;
        let reasons = no_event_reasons(USER_CONTEXT_AND_EMPTY_FIXTURE)?;
        log.note(format!("reasons={reasons:?}"))?;
        for (skipped, reason) in [
            (1, CodexNoEventReason::EnvironmentContext),
            (2, CodexNoEventReason::EmptyContent),
            (4, CodexNoEventReason::EnvironmentContext),
        ] {
            anyhow::ensure!(
                per_line[skipped].is_empty() && reasons[skipped] == Some(reason),
                "line {} is not skipped as {reason:?}; {}",
                skipped + 1,
                log.hint()
            );
        }
        anyhow::ensure!(
            user_messages(&per_line) == ["List the files.", "Now list the subdirectory."],
            "both prompts convert; {}",
            log.hint()
        );
        Ok(())
    }

    /// The public byte-stream parser is the one framing/classification path for
    /// live and completed rollouts. Pin transport details that a line-oriented
    /// test reader can otherwise silently implement differently.
    #[test]
    fn test_event_parser_preserves_stream_and_projection_contract() -> Result<()> {
        fn append_record(bytes: &mut Vec<u8>, record: &str, terminator: &[u8]) -> u64 {
            let offset = bytes.len() as u64;
            bytes.extend_from_slice(b" \t");
            bytes.extend_from_slice(record.as_bytes());
            bytes.extend_from_slice(b"  ");
            bytes.extend_from_slice(terminator);
            offset
        }

        let log = PersistentTestLog::new("event-parser-stream-projection-contract")?;
        let developer = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "developer",
                "content": [{ "type": "input_text", "text": "generated instructions" }]
            }
        })
        .to_string();
        let system = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.010Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "system",
                "content": [{ "type": "input_text", "text": "generated system control" }]
            }
        })
        .to_string();
        let environment = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.020Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "<environment_context>\r\n<cwd>/work</cwd>\r\n</environment_context>"
                }]
            }
        })
        .to_string();
        let world_state = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.030Z",
            "type": "world_state",
            "payload": { "turn_id": "turn-stream", "cwd": "/work" }
        })
        .to_string();
        let user = serde_json::json!({
            "timestamp": "2026-08-17T08:00:01.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Inspect café.rs exactly" }]
            }
        })
        .to_string();
        let malformed = r#"{"timestamp":"broken""#;
        let legacy_shell = make_shell_call_failed("cat missing", "missing file");
        let response_call =
            make_response_item_function_call("exec_command", r#"{"cmd":"sed -n '1,20p' café.rs"}"#);
        let final_assistant = serde_json::json!({
            "timestamp": "2026-08-17T08:00:04.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Inspection complete." }]
            }
        })
        .to_string();

        let mut bytes = b"\r\n".to_vec();
        let developer_offset = append_record(&mut bytes, &developer, b"\r\n");
        let system_offset = append_record(&mut bytes, &system, b"\n");
        let environment_offset = append_record(&mut bytes, &environment, b"\r\n");
        let world_state_offset = append_record(&mut bytes, &world_state, b"\n");
        let user_offset = append_record(&mut bytes, &user, b"\r\n");
        let malformed_offset = append_record(&mut bytes, malformed, b"\n");
        let legacy_offset = append_record(&mut bytes, &legacy_shell, b"\r\n");
        let response_call_offset = append_record(&mut bytes, &response_call, b"\n");
        let final_offset = append_record(&mut bytes, &final_assistant, b"");
        let physical_len = bytes.len() as u64;

        let mut parser = CodexSessionEventParser::new(0);
        let mut projected = Vec::new();
        for chunk in bytes.chunks(17) {
            projected.extend(parser.parse_new_content(chunk));
        }
        log.note(format!(
            "offsets={{developer:{developer_offset}, system:{system_offset}, \
             environment:{environment_offset}, world_state:{world_state_offset}, \
             user:{user_offset}, malformed:{malformed_offset}, legacy:{legacy_offset}, \
             response_call:{response_call_offset}, final:{final_offset}}}\n\
             physical_len={physical_len}\nprojected={projected:#?}"
        ))?;

        anyhow::ensure!(
            parser.offset() == physical_len && parser.has_partial_record(),
            "unterminated final record was not buffered at the physical EOF; {}",
            log.hint()
        );

        let mut events = Vec::new();
        let mut error_offsets = Vec::new();
        for result in projected {
            match result {
                Ok(batch) => events.extend(batch),
                Err(SessionWatcherError::JsonParse { offset, .. }) => error_offsets.push(offset),
                Err(error) => anyhow::bail!("unexpected projection error: {error}; {}", log.hint()),
            }
        }
        anyhow::ensure!(
            error_offsets == [malformed_offset],
            "malformed-record recovery lost its exact byte offset: {error_offsets:?}; {}",
            log.hint()
        );

        let final_batch = parser
            .finish()
            .transpose()
            .with_context(|| format!("finish unterminated final record; {}", log.hint()))?
            .context("expected one unterminated final record")?;
        events.extend(final_batch);
        log.note(format!("events={events:#?}"))?;

        anyhow::ensure!(
            parser.offset() == physical_len && !parser.has_partial_record(),
            "finish leaked its synthetic delimiter into parser state; {}",
            log.hint()
        );
        anyhow::ensure!(
            events.iter().map(|event| event.file_offset).collect::<Vec<_>>()
                == [
                    user_offset,
                    legacy_offset,
                    legacy_offset,
                    response_call_offset,
                    final_offset,
                ],
            "semantic event offsets drifted from physical JSONL line starts; {}",
            log.hint()
        );
        anyhow::ensure!(
            events.iter().map(|event| event.raw_json.as_deref()).collect::<Vec<_>>()
                == [
                    Some(user.as_str()),
                    Some(legacy_shell.as_str()),
                    Some(legacy_shell.as_str()),
                    Some(response_call.as_str()),
                    Some(final_assistant.as_str()),
                ],
            "raw_json did not use the live framer's CRLF/outer-whitespace normalization; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[0].entry_type,
                SessionEntryType::UserMessage { ref content }
                    if content == "Inspect café.rs exactly"
            ),
            "genuine user content was not preserved exactly; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[1].entry_type,
                SessionEntryType::ToolUse {
                    ref tool_name,
                    tool_id: Some(ref tool_id),
                    ..
                } if tool_name == "Bash" && tool_id == "call_err456"
            ) && matches!(
                events[2].entry_type,
                SessionEntryType::ToolResult {
                    ref tool_id,
                    ref content,
                    is_error: true,
                } if tool_id == "call_err456" && content == "missing file"
            ),
            "legacy terminal shell call did not retain its two-event identity; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[3].entry_type,
                SessionEntryType::ToolUse {
                    ref tool_name,
                    tool_id: Some(ref tool_id),
                    ..
                } if tool_name == "exec_command" && tool_id == "call_response_item"
            ),
            "current response-item tool identity changed; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[4].entry_type,
                SessionEntryType::AgentMessage {
                    ref content,
                    is_thinking: false,
                } if content == "Inspection complete."
            ),
            "unterminated final assistant record was not projected; {}",
            log.hint()
        );
        log.note("result=ok")?;
        Ok(())
    }

    // ========================================================================
    // Integration Tests
    // ========================================================================

    #[tokio::test]
    async fn test_watcher_detects_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.rollout.jsonl");

        // Create initial file with header
        let header = make_session_meta();
        fs::write(&session_path, format!("{}\n", header))
            .await
            .expect("Failed to write");

        let mut watcher = CodexSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Should receive header
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::SessionHeader { .. }
        ));

        // Append message
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let message = make_message("assistant", "Hello!");
        file.write_all(format!("{}\n", message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should receive message
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_watcher_batched_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.rollout.jsonl");

        fs::write(&session_path, "").await.expect("Failed to create");

        let mut watcher = CodexSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Write multiple entries at once
        // Note: make_shell_call produces 2 events (ToolUse + ToolResult), so 5 entries = 6 events
        let entries = [
            make_session_meta(),                     // 1 event
            make_message("user", "Message 1"),       // 1 event
            make_message("assistant", "Response 1"), // 1 event
            make_shell_call("ls", "files"),          // 2 events (ToolUse + ToolResult)
            make_message("assistant", "Done!"),      // 1 event
        ];

        let content = entries.join("\n") + "\n";
        fs::write(&session_path, content).await.expect("Failed to write");

        // Should receive all events (5 entries but 6 events due to shell call with output)
        let expected_events = 6;
        let mut received = 0;
        while received < expected_events {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(_)) => received += 1,
                Ok(None) => panic!("Channel closed after {} events", received),
                Err(_) => panic!("Timeout after {} events", received),
            }
        }

        assert_eq!(received, expected_events);
        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.rollout.jsonl");

        // Create file with existing entries
        let entries = [make_session_meta(), make_message("user", "Old message")];
        fs::write(&session_path, entries.join("\n") + "\n")
            .await
            .expect("Failed to write");

        let mut watcher = CodexSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(true).await.expect("Failed to start");

        // Give watcher time to seek
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Append new entry
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let new_message = make_message("assistant", "New response");
        file.write_all(format!("{}\n", new_message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should only receive the new entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::AgentMessage { content, .. } => {
                assert_eq!(content, "New response");
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }

        watcher.stop().await.expect("Failed to stop");
    }
}
