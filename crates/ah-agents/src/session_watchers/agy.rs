// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI Session File Watcher
//!
//! This module provides [`AntiGravitySessionWatcher`] for monitoring AntiGravity CLI
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! `agy` keeps no state under `~/.antigravity` — everything lives under
//! `~/.gemini`, in a *data root* named by `--app_data_dir`:
//!
//! ```text
//! ~/.gemini/<root>/brain/<conversation-id>/.system_generated/logs/transcript_full.jsonl  (complete)
//! ~/.gemini/<root>/brain/<conversation-id>/.system_generated/logs/transcript.jsonl       (lossy)
//! ~/.gemini/<root>/conversations/<conversation-id>.db                                    (authoritative)
//! ```
//!
//! Without `--app_data_dir`, `<root>` is `antigravity-cli` and holds real
//! directories. With `--app_data_dir=antigravity`, `<root>` is `antigravity`
//! and `~/.gemini/antigravity-cli/brain/<id>` is a symlink into it.
//!
//! The two transcripts carry the same steps. `transcript.jsonl` elides long
//! fields and lists them in `truncated_fields`; `transcript_full.jsonl` keeps
//! them. This watcher parses whichever file it is given (the line format is
//! the same). One-shot readers that convert a conversation resolve the
//! complete one first; see [`crate::agy_session::source`]. The live recorder
//! (`recorder_ingest`) applies the same precedence when it selects the file
//! to tail.
//!
//! The authoritative store is `conversations/<id>.db` (SQLite holding
//! protobuf step messages), or the IDE's sealed `conversations/<id>.pb`. A
//! conversation with a transcript is read from the transcript, and its
//! database is consulted only for a call the transcript lost. A conversation
//! with only a store is read from the store: [`crate::agy_session::trajectory`]
//! renders each step as the transcript record the mirror would hold, so one
//! parser converts both. See
//! [`docs/research/AntiGravity-Session-File-Format.md`] for the full derivation.
//!
//! # Entry Format
//!
//! One JSON object per line. Every entry carries `step_index`, `source`
//! (`SYSTEM` | `MODEL` | `USER_EXPLICIT`), `type`, `status` (`DONE` | `RUNNING`)
//! and `created_at`; most also carry `content`.
//!
//! - `{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT",...,"content":"<USER_REQUEST>…</USER_REQUEST>…"}`
//! - `{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE",...,"content":"…","thinking":"…","tool_calls":[{"name":"grep_search","args":{…}}]}`
//! - `{"step_index":10,"source":"MODEL","type":"RUN_COMMAND",...,"content":"Created At: …\nCompleted At: …"}`
//!
//! Two format properties drive the parsing below:
//!
//! * `tool_calls[].args` values are **JSON-encoded strings** (double-encoded),
//!   so each value is decoded once before being surfaced.
//! * There is **no native tool-call id** in a transcript. Correlation is
//!   positional, so we synthesize `agy:<step_index>:<ordinal>` as the tool id
//!   and pair each tool-result entry with the oldest pending call of the
//!   latest planner step. A store names its calls, and its IDs are used as
//!   they are.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IncrementalJsonlParser, JsonlFramingLimits,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherError,
    SessionWatcherResult,
};
use crate::agy_session::TOOL_RESULT_TYPES;
use crate::agy_session::overlay::{OverlayStats, TranscriptOverlay};
use crate::agy_session::source::database_of_transcript;
use crate::agy_session::trajectory::{self, AgyStoreKind};

/// What a `.pb` trajectory's metadata says of its content (its length,
/// modification time and, on Unix, inode): the watcher reads it again only
/// when this changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProtobufStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    inode: u64,
}

impl ProtobufStamp {
    /// The stamp of the file at `path`, not following a symlink; `None`
    /// when it cannot be read (it is then read, and the read says why).
    fn of(path: &Path) -> Option<Self> {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
        #[cfg(not(unix))]
        let inode = 0;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            inode,
        })
    }
}

/// Build the positional tool id used to correlate a call with its result.
///
/// `agy` emits no tool-call identifier, so AH derives one from the step index
/// that produced the call plus the call's ordinal within that step. Entries
/// written before `step_index` existed (or hand-built fixtures that omit it)
/// fall back to `unknown`, which still pairs consistently within a file.
fn synthetic_tool_id(step_index: Option<u64>, ordinal: usize) -> String {
    match step_index {
        Some(index) => format!("agy:{index}:{ordinal}"),
        None => format!("agy:unknown:{ordinal}"),
    }
}

/// Unwrap the `<USER_REQUEST>` envelope `agy` wraps around user turns.
///
/// Returns the inner request when the envelope is present, otherwise the input
/// unchanged so hand-written fixtures and future format changes degrade to
/// "pass the content through" rather than to an empty message.
fn extract_user_request(content: &str) -> &str {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    let Some(start) = content.find(OPEN) else {
        return content;
    };
    let body = &content[start + OPEN.len()..];
    match body.find(CLOSE) {
        Some(end) => body[..end].trim(),
        None => body.trim(),
    }
}

/// Decode `tool_calls[].args`, whose values are JSON-encoded strings.
///
/// `agy` serializes each argument value a second time, so a boolean argument
/// arrives as the five characters `false` and a string argument arrives with
/// its own quotes embedded. Decoding once yields the value the model actually
/// passed; values that are not valid JSON are kept verbatim.
fn decode_tool_args(args: Option<&Value>) -> Value {
    let Some(Value::Object(map)) = args else {
        return args.cloned().unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    };

    let decoded = map
        .iter()
        .map(|(key, value)| {
            let decoded = match value.as_str() {
                Some(raw) => crate::session_watchers::parse_embedded_json::<Value>(raw)
                    .unwrap_or_else(|| value.clone()),
                None => value.clone(),
            };
            (key.clone(), decoded)
        })
        .collect::<serde_json::Map<_, _>>();

    Value::Object(decoded)
}

/// Why the converter deliberately projects an AntiGravity step to no event.
///
/// Each is a documented skip, so `ah session-file audit` can tell a record
/// skipped by design from a lost one
/// (`docs/research/AntiGravity-Session-File-Format.md`, "Steps that convert
/// to no event"). `SYSTEM_MESSAGE`, `CHECKPOINT` and `ERROR_MESSAGE` were
/// decided in FSA2 round E (FSA1 class 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AntiGravityNoEventReason {
    /// `CONVERSATION_HISTORY`: the digest of *other*, earlier conversations
    /// `agy` injects as context. It is not a turn of this conversation, and
    /// indexing it would make this session match the other sessions' text.
    PriorConversationDigest,
    /// `SYSTEM_MESSAGE`, `EPHEMERAL_MESSAGE`, `KNOWLEDGE_ARTIFACTS`,
    /// `DIRECTORY_RULES`, `RETRIEVE_MEMORY`: prompt scaffolding and context
    /// the harness injects for one model call (reminders, knowledge items,
    /// rule files, the memories a lookup found), not a turn.
    InjectedContext,
    /// A user, planner or question step with no text and no calls: a step
    /// whose content was cleared (`status` `CLEARED`) or never generated.
    EmptyStep,
    /// `CODE_ACKNOWLEDGEMENT` without written feedback: the user accepted or
    /// rejected an edit in the IDE; the decision has no text to convert.
    CodeAcknowledgement,
    /// `CHECKPOINT`: the summary `agy` writes when it truncates the context,
    /// a model-written digest of earlier steps of this same conversation,
    /// which the transcript holds in full.
    CompactionSummary,
    /// `ERROR_MESSAGE` that answers no call: an internal model-retry
    /// diagnostic (`error`), neither the user's nor the model's message. One
    /// that names its call is that call's failed result and converts.
    ErrorNotice,
}

impl AntiGravityNoEventReason {
    /// A stable kebab-case name, for reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PriorConversationDigest => "prior-conversation-digest",
            Self::InjectedContext => "injected-context",
            Self::EmptyStep => "empty-step",
            Self::CodeAcknowledgement => "code-acknowledgement",
            Self::CompactionSummary => "compaction-summary",
            Self::ErrorNotice => "error-notice",
        }
    }
}

/// A string field of a record that holds more than whitespace.
fn text_field<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

/// The call a store record says its step answers (`tool_call` with a name).
fn answered_call(record: &Value) -> Option<&Value> {
    record.get("tool_call").filter(|call| text_field(call, "name").is_some())
}

/// Where the trajectory a watcher reads comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// `transcript_full.jsonl` or `transcript.jsonl`, tailed line by line.
    Transcript,
    /// A trajectory store, whose steps are rendered as transcript records
    /// ([`trajectory`]).
    Store(AgyStoreKind),
}

/// The conversation database consulted for calls a transcript lost.
#[derive(Debug, Default)]
enum DatabaseLookup {
    /// Not looked for yet.
    #[default]
    Unresolved,
    /// No database next to the transcript, or it could not be opened.
    Unavailable,
    Open(rusqlite::Connection),
}

/// Per-file state of the conversion: which calls are still waiting for the
/// step that answers them.
#[derive(Debug, Default)]
struct PairingState {
    /// `(step index, call ID)` of every call announced and not yet answered,
    /// in order.
    pending: Vec<(Option<u64>, String)>,
    /// Every call ID announced so far.
    announced: HashSet<String>,
    /// The step index of the latest `PLANNER_RESPONSE`, whatever it holds:
    /// the step whose calls a result without a call ID answers. `None`
    /// before the first planner step.
    latest_planner: Option<Option<u64>>,
    database: DatabaseLookup,
}

impl PairingState {
    /// Take the call a result step without a call ID answers: the oldest
    /// pending call of the latest planner step. `agy` answers a planner
    /// step's calls in call order, right after it. A call an earlier planner
    /// step left unanswered (a command still running, a call cancelled) never
    /// takes a later step's result: when the latest planner step announced no
    /// call that is still pending (its content was cleared, FSA2m class M9),
    /// there is none to take.
    fn take_positional(&mut self) -> Option<String> {
        let latest = self.latest_planner?;
        let position = self.pending.iter().position(|(step, _)| *step == latest)?;
        Some(self.pending.remove(position).1)
    }

    /// Mark `id` answered.
    fn answer(&mut self, id: &str) {
        if let Some(position) = self.pending.iter().position(|(_, pending)| pending == id) {
            self.pending.remove(position);
        }
    }

    /// The conversation database next to `transcript`, opened once.
    fn database(&mut self, transcript: &Path) -> Option<&rusqlite::Connection> {
        if matches!(self.database, DatabaseLookup::Unresolved) {
            self.database = database_of_transcript(transcript)
                .and_then(|db| trajectory::open_database(&db).ok())
                .map_or(DatabaseLookup::Unavailable, DatabaseLookup::Open);
        }
        match &self.database {
            DatabaseLookup::Open(conn) => Some(conn),
            _ => None,
        }
    }
}

/// AntiGravity CLI session file watcher.
///
/// Monitors one transcript (`transcript_full.jsonl` or `transcript.jsonl`),
/// or one trajectory store (`conversations/<id>.db`, or the IDE's sealed
/// `conversations/<id>.pb`, whose steps it renders as transcript records,
/// [`trajectory`]), and emits [`SessionFileEvent`]s for user messages,
/// assistant text, tool calls, and tool results.
///
/// # Pairing a call with its result
///
/// A transcript names no call IDs: a result step answers the oldest pending
/// call of the latest planner step, and both get the
/// positional ID `agy:<planner step>:<ordinal>`. A store names them: a planner
/// step's `tool_calls[].id`, and the `tool_call` a tool step answers. A tool
/// step whose call no planner step announced (the planner step's content was
/// cleared, FSA2m class M9) yields the call from its own `tool_call` first.
/// A transcript result with no pending call is looked up in the
/// conversation database next to the transcript, which records the call on
/// that step; only when neither has it is the result left without its call.
/// A tool step whose `source` is `USER_EXPLICIT` (an edit or a terminal
/// command the user ran in the IDE) answers no call: it converts to an
/// execution of its own, named after the step type (`run_command`,
/// `code_action`) with `args` `{"initiated_by": "user"}`.
#[derive(Debug)]
pub struct AntiGravitySessionWatcher {
    session_path: PathBuf,
    source: Source,
    running: Arc<AtomicBool>,
    offset: Arc<AtomicU64>,
    /// A store watcher has read every step the store held once.
    store_read: Arc<AtomicBool>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    pairing: Arc<Mutex<PairingState>>,
    /// The source is read once as a complete source
    /// ([`SessionFileWatcher::prepare_complete_read`]): a store that cannot
    /// be read then ends the read instead of being retried on the next poll.
    complete_read: bool,
    /// Whose trajectory it is: AntiGravity's, or a Windsurf Cascade
    /// ([`Self::for_windsurf`]), which the same decoder reads.
    agent_type: AgentType,
    /// A store's steps are filled from the AntiGravity transcript mirror
    /// beside it ([`TranscriptOverlay`]); Windsurf writes no mirror.
    transcript_overlay: bool,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl AntiGravitySessionWatcher {
    /// Create a new AntiGravity session watcher for one transcript file or
    /// trajectory store.
    pub fn new(session_path: PathBuf) -> Self {
        let source = AgyStoreKind::of_path(&session_path).map_or(Source::Transcript, Source::Store);
        Self {
            session_path,
            source,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            store_read: Arc::new(AtomicBool::new(false)),
            parse_failures: EntryParseFailures::new(),
            pairing: Arc::new(Mutex::new(PairingState::default())),
            complete_read: false,
            agent_type: AgentType::AntiGravity,
            transcript_overlay: true,
            shutdown_tx: None,
        }
    }

    /// A watcher for a Windsurf Cascade trajectory,
    /// `~/.codeium/windsurf/cascade/<id>.pb`: the same sealed
    /// `Trajectory` message as AntiGravity's IDE `.pb`, sealed with the same
    /// language-server key ([`crate::windsurf_session`]). Its events are
    /// Windsurf's, and no AntiGravity transcript mirror is looked for.
    pub fn for_windsurf(session_path: PathBuf) -> Self {
        let mut watcher = Self::new(session_path);
        watcher.source = Source::Store(AgyStoreKind::Protobuf);
        watcher.agent_type = AgentType::Windsurf;
        watcher.transcript_overlay = false;
        watcher
    }

    /// Why the converter projects `record` to no event by design, or `None`
    /// when it converts the record or does not say
    /// ([`AntiGravityNoEventReason`]). Depends only on the record.
    pub fn no_event_reason(record: &Value) -> Option<AntiGravityNoEventReason> {
        let kind = record.get("type").and_then(Value::as_str)?;
        if answered_call(record).is_some() {
            return None;
        }
        match kind {
            "CONVERSATION_HISTORY" => Some(AntiGravityNoEventReason::PriorConversationDigest),
            "SYSTEM_MESSAGE"
            | "EPHEMERAL_MESSAGE"
            | "KNOWLEDGE_ARTIFACTS"
            | "DIRECTORY_RULES"
            | "RETRIEVE_MEMORY" => Some(AntiGravityNoEventReason::InjectedContext),
            "CHECKPOINT" => Some(AntiGravityNoEventReason::CompactionSummary),
            "ERROR_MESSAGE" => Some(AntiGravityNoEventReason::ErrorNotice),
            "CODE_ACKNOWLEDGEMENT" if text_field(record, "content").is_none() => {
                Some(AntiGravityNoEventReason::CodeAcknowledgement)
            }
            "USER_INPUT" | "ASK_QUESTION" if text_field(record, "content").is_none() => {
                Some(AntiGravityNoEventReason::EmptyStep)
            }
            "PLANNER_RESPONSE"
                if text_field(record, "content").is_none()
                    && text_field(record, "thinking").is_none()
                    && record
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_none_or(|calls| calls.is_empty()) =>
            {
                Some(AntiGravityNoEventReason::EmptyStep)
            }
            _ => None,
        }
    }

    /// Parse a single transcript line without running the watch loop.
    ///
    /// Exposed so the session writer's round-trip test can assert that what AH
    /// writes is what AH reads back — the property that actually matters for
    /// session forking, and the one a writer-only test cannot check. Lines
    /// parsed through one watcher share its call pairing.
    pub fn parse_entry_for_test(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        self.parse_entry(line_offset, json_line)
    }

    /// Convert one complete record of this watcher's source, without running
    /// the watch loop: a transcript line, or a store step rendered by
    /// [`trajectory::read_store`].
    ///
    /// The records of one source go through one watcher, in source order, so
    /// they share its call pairing; a record's events then depend only on it,
    /// the records before it and the conversation database the pairing may
    /// consult. `ah session import` converts a session record by record this
    /// way, so it can keep every record that yields no event
    /// (`specs/Fleet-Session-Archive.md` §3 "Upload format").
    pub fn convert_line(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        self.parse_entry(line_offset, json_line)
    }

    /// Parse a transcript line (or a rendered store record) into zero or
    /// more events.
    fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let value: Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse AntiGravity transcript entry: {e}"),
            })?;

        let entries = {
            let mut pairing = self.pairing.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            self.convert_record(&value, &mut pairing)
        };

        // The step's own time, so the AHR and the index keep when it
        // happened rather than when it was read.
        let created_at = value
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| stamp.with_timezone(&chrono::Utc));

        let mut file_events = Vec::with_capacity(entries.len());
        for entry in entries {
            let event_id = format!("agy-{}", Uuid::new_v4());
            let mut event =
                SessionFileEvent::new(event_id, entry, line_offset, self.agent_type.clone());
            event.raw_json = Some(json_line.to_string());
            if let Some(created_at) = created_at {
                event.detected_at = created_at;
            }
            file_events.push(event);
        }

        Ok(file_events)
    }

    /// The entries one record converts to, advancing the call pairing.
    fn convert_record(&self, value: &Value, pairing: &mut PairingState) -> Vec<SessionEntryType> {
        let entry_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let step_index = value.get("step_index").and_then(Value::as_u64);

        // A store record that answers a call: a result, whatever the step's
        // type (an `ERROR_MESSAGE` that answers a call is its failure).
        if let Some(call) = answered_call(value) {
            return Self::answer_recorded_call(value, call, step_index, pairing);
        }

        match entry_type {
            // The only user-authored entry type. `content` is an envelope, not
            // the raw prompt, so unwrap `<USER_REQUEST>` and drop the trailing
            // `<ADDITIONAL_METADATA>` block (wall clock, workspace listing) —
            // otherwise a forked session replays a stale clock as user intent.
            "USER_INPUT" => match text_field(value, "content") {
                Some(content) => vec![SessionEntryType::UserMessage {
                    content: extract_user_request(content).to_string(),
                }],
                None => Vec::new(),
            },

            // The assistant turn: prose in `content`, reasoning in `thinking`,
            // and zero or more calls in `tool_calls`. One whose content was
            // cleared converts to nothing (`EmptyStep`).
            "PLANNER_RESPONSE" => {
                pairing.latest_planner = Some(step_index);
                let mut entries = Vec::new();

                if let Some(thinking) = text_field(value, "thinking") {
                    entries.push(SessionEntryType::AgentMessage {
                        content: thinking.to_string(),
                        is_thinking: true,
                    });
                }

                if let Some(content) = text_field(value, "content") {
                    entries.push(SessionEntryType::AgentMessage {
                        content: content.to_string(),
                        is_thinking: false,
                    });
                }

                if let Some(tool_calls) = value.get("tool_calls").and_then(|v| v.as_array()) {
                    for (ordinal, tool_call) in tool_calls.iter().enumerate() {
                        // A store names the call; a transcript does not, so
                        // the ID is positional.
                        let tool_id = text_field(tool_call, "id")
                            .map(str::to_string)
                            .unwrap_or_else(|| synthetic_tool_id(step_index, ordinal));
                        pairing.announced.insert(tool_id.clone());
                        pairing.pending.push((step_index, tool_id.clone()));
                        entries.push(SessionEntryType::ToolUse {
                            tool_name: tool_call
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string(),
                            tool_id: Some(tool_id),
                            args: decode_tool_args(tool_call.get("args")),
                        });
                    }
                }

                entries
            }

            // A tool step the user ran in the IDE (an edit, a terminal
            // command): no model call announced it and none waits for it, so
            // it is converted as an execution of its own.
            kind if TOOL_RESULT_TYPES.contains(&kind)
                && value.get("source").and_then(Value::as_str) == Some("USER_EXPLICIT") =>
            {
                let tool_id = format!("{}:user", synthetic_tool_id(step_index, 0));
                vec![
                    SessionEntryType::ToolUse {
                        tool_name: kind.to_ascii_lowercase(),
                        tool_id: Some(tool_id.clone()),
                        args: serde_json::json!({ "initiated_by": "user" }),
                    },
                    Self::tool_result(value, tool_id),
                ]
            }

            kind if TOOL_RESULT_TYPES.contains(&kind) => {
                self.answer_positional(value, step_index, pairing)
            }

            // SYSTEM-owned retry diagnostics do not identify a tool call and
            // commonly appear between model retries that later succeed. Treating
            // them as positional tool results invents failed executions and can
            // complete an unrelated pending call. The raw transcript remains the
            // diagnostic source; the structured timeline omits these rows until
            // its contract has a dedicated model-retry event.
            "ERROR_MESSAGE" => Vec::new(),

            "ASK_QUESTION" => match text_field(value, "content") {
                Some(content) => vec![SessionEntryType::AgentMessage {
                    content: content.to_string(),
                    is_thinking: false,
                }],
                None => Vec::new(),
            },

            // The user's written feedback on an edit is a user turn; a bare
            // accept or reject has no text (`CodeAcknowledgement`).
            "CODE_ACKNOWLEDGEMENT" => match text_field(value, "content") {
                Some(feedback) => vec![SessionEntryType::UserMessage {
                    content: feedback.to_string(),
                }],
                None => Vec::new(),
            },

            // Prompt scaffolding and context bookkeeping. These are real,
            // expected entry types — emitting `Unknown` for them would bury the
            // genuinely unrecognized ones under tens of thousands of events
            // (SYSTEM_MESSAGE alone is 60% of a transcript). The documented
            // reasons are [`AntiGravityNoEventReason`].
            "SYSTEM_MESSAGE"
            | "CHECKPOINT"
            | "CONVERSATION_HISTORY"
            | "EPHEMERAL_MESSAGE"
            | "KNOWLEDGE_ARTIFACTS"
            | "DIRECTORY_RULES"
            // A memory lookup (Windsurf's Cascade): its payload holds no
            // text; the memories reach the model as context.
            | "RETRIEVE_MEMORY" => Vec::new(),

            other => vec![SessionEntryType::Unknown {
                description: format!("Unknown AntiGravity transcript type: {other}"),
            }],
        }
    }

    /// A result step of a store, which names the call it answers: the call
    /// first when no planner step announced it, then the result.
    fn answer_recorded_call(
        value: &Value,
        call: &Value,
        step_index: Option<u64>,
        pairing: &mut PairingState,
    ) -> Vec<SessionEntryType> {
        let tool_id = text_field(call, "id")
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}:answered", synthetic_tool_id(step_index, 0)));
        let mut entries = Vec::new();
        if pairing.announced.insert(tool_id.clone()) {
            entries.push(SessionEntryType::ToolUse {
                tool_name: text_field(call, "name").unwrap_or("unknown").to_string(),
                tool_id: Some(tool_id.clone()),
                args: decode_tool_args(call.get("args")),
            });
        } else {
            pairing.answer(&tool_id);
        }
        entries.push(Self::tool_result(value, tool_id));
        entries
    }

    /// A transcript result step, which names no call: it answers the call
    /// [`PairingState::take_positional`] picks; with none pending, the call
    /// the conversation database records on this step; with neither, it is a
    /// result without its call, kept under the positional ID of the step
    /// before it.
    fn answer_positional(
        &self,
        value: &Value,
        step_index: Option<u64>,
        pairing: &mut PairingState,
    ) -> Vec<SessionEntryType> {
        if let Some(tool_id) = pairing.take_positional() {
            return vec![Self::tool_result(value, tool_id)];
        }
        let recorded = match (self.source, step_index) {
            (Source::Transcript, Some(index)) => pairing
                .database(&self.session_path)
                .and_then(|conn| trajectory::recorded_tool_call(conn, index).ok().flatten()),
            _ => None,
        };
        if let Some(call) = recorded {
            let tool_id = format!("{}:recorded", synthetic_tool_id(step_index, 0));
            pairing.announced.insert(tool_id.clone());
            return vec![
                SessionEntryType::ToolUse {
                    tool_name: text_field(&call, "name").unwrap_or("unknown").to_string(),
                    tool_id: Some(tool_id.clone()),
                    args: decode_tool_args(call.get("args")),
                },
                Self::tool_result(value, tool_id),
            ];
        }
        vec![Self::tool_result(
            value,
            synthetic_tool_id(step_index.map(|i| i.saturating_sub(1)), 0),
        )]
    }

    /// The result entry of a step: its `content`, an error when the step
    /// failed (a store's `error`, or status `ERROR`).
    fn tool_result(value: &Value, tool_id: String) -> SessionEntryType {
        let error = text_field(value, "error");
        let failed = error.is_some()
            || value.get("status").and_then(Value::as_str) == Some("ERROR")
            || value.get("type").and_then(Value::as_str) == Some("ERROR_MESSAGE");
        let content = match (text_field(value, "content"), error) {
            (Some(content), _) => content.to_string(),
            (None, Some(error)) => error.to_string(),
            (None, None) => String::new(),
        };
        SessionEntryType::ToolResult {
            tool_id,
            content,
            is_error: failed,
        }
    }

    /// Read a trajectory store's steps from `next_index` on, rendered, in
    /// order, with what the store lost filled from the transcript beside it
    /// (`overlay`, [`TranscriptOverlay`]); `add_missing` also adds the
    /// transcript steps the store does not hold (a complete read). A `.pb`
    /// is re-read whole (it is rewritten whole); a `.db` is queried for the
    /// new rows.
    fn read_store_steps(
        path: &Path,
        kind: AgyStoreKind,
        next_index: u64,
        overlay: Option<&TranscriptOverlay>,
        add_missing: bool,
    ) -> Result<Vec<trajectory::AgyStoreRecord>, trajectory::AgyStoreError> {
        let read = match kind {
            // At most a session read budget of step values per poll; the
            // rest is read on the next one (SEC-681).
            AgyStoreKind::Database => trajectory::read_database_within(
                path,
                next_index,
                JsonlFramingLimits::SESSION_WATCHERS.max_session_read_bytes,
            )?,
            AgyStoreKind::Protobuf => trajectory::read_protobuf(path)?,
        };
        let records: Vec<_> = read
            .records
            .into_iter()
            .filter(|record| record.step_index >= next_index)
            .collect();
        let Some(overlay) = overlay else {
            return Ok(records);
        };
        let (records, stats) = overlay.apply(records, next_index, add_missing);
        if stats != OverlayStats::default() {
            debug!(
                "AntiGravitySessionWatcher: {} filled from its transcript: {stats:?}",
                path.display()
            );
        }
        Ok(records)
    }

    /// Convert and send `records`, advancing `offset` past each (only
    /// advancing it while `skip_existing`). `false` when the receiver is
    /// gone.
    async fn emit_store_records(
        &self,
        records: Vec<trajectory::AgyStoreRecord>,
        skip_existing: bool,
        event_tx: &mpsc::Sender<SessionFileEvent>,
    ) -> bool {
        for record in records {
            let next = record.step_index.saturating_add(1);
            if !skip_existing {
                match self.parse_entry(record.step_index, &record.json) {
                    Ok(events) => {
                        for event in events {
                            if event_tx.send(event).await.is_err() {
                                return false;
                            }
                        }
                    }
                    Err(error) => self.parse_failures.record(
                        "AntiGravitySessionWatcher",
                        Some(record.step_index),
                        &error,
                    ),
                }
            }
            self.offset.store(next, Ordering::Relaxed);
        }
        true
    }

    /// The watch loop of a trajectory store: poll the store, emit the steps
    /// not seen yet, and mark the store read once a poll found nothing new.
    /// `offset` is the index of the next step to read. The transcript
    /// beside the store, when there is one, fills what the store lost
    /// ([`TranscriptOverlay`]).
    async fn watch_store_loop(
        watcher: AntiGravitySessionWatcher,
        kind: AgyStoreKind,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let running = watcher.running.clone();
        let offset = watcher.offset.clone();
        let path = watcher.session_path.clone();
        let mut skip_existing = start_from_end;
        let overlay_path = path.clone();
        let transcript_overlay = watcher.transcript_overlay;
        let overlay = tokio::task::spawn_blocking(move || {
            transcript_overlay
                .then(|| TranscriptOverlay::beside_store(&overlay_path))
                .flatten()
                .filter(|overlay| !overlay.is_empty())
        })
        .await
        .ok()
        .flatten()
        .map(Arc::new);
        // A complete read reads the store once, so the transcript steps it
        // lacks are added; a live store may still be catching up.
        let add_missing = watcher.complete_read;
        // Set once a complete read fell back to the transcript.
        let mut exhausted = false;
        // A `.pb` is rewritten whole, and read whole: it is read again only
        // when its stamp changed since the last read, and whether that read
        // succeeded (SEC-681).
        let mut last_read: Option<(ProtobufStamp, bool)> = None;
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            if exhausted {
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }
            let stamp =
                (kind == AgyStoreKind::Protobuf).then(|| ProtobufStamp::of(&path)).flatten();
            if let (Some(stamp), Some((read_stamp, succeeded))) = (stamp, last_read) {
                if stamp == read_stamp {
                    if succeeded {
                        watcher.store_read.store(true, Ordering::Release);
                    }
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                }
            }
            let next_index = offset.load(Ordering::Relaxed);
            let path_for_read = path.clone();
            let overlay_for_read = overlay.clone();
            let read = tokio::task::spawn_blocking(move || {
                Self::read_store_steps(
                    &path_for_read,
                    kind,
                    next_index,
                    overlay_for_read.as_deref(),
                    add_missing,
                )
            })
            .await;
            if let Some(stamp) = stamp {
                last_read = Some((stamp, matches!(read, Ok(Ok(_)))));
            }
            match read {
                Ok(Ok(records)) if records.is_empty() => {
                    watcher.store_read.store(true, Ordering::Release);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(Ok(records)) => {
                    if !watcher.emit_store_records(records, skip_existing, &event_tx).await {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    skip_existing = false;
                }
                Ok(Err(error)) if watcher.complete_read => {
                    let Some(overlay) = overlay.as_deref() else {
                        // Nobody writes a complete store, so a failed read (a
                        // `.pb` that does not decrypt, a `.db` that does not
                        // open) will fail again: end the read, which the
                        // reader reports as incomplete, rather than retry it
                        // forever.
                        warn!(
                            "AntiGravitySessionWatcher: cannot read store {} during a complete \
                             read: {error}",
                            path.display()
                        );
                        running.store(false, Ordering::Relaxed);
                        return;
                    };
                    // The conversation is not lost with its store: read the
                    // transcript beside it, and count the store's failure.
                    watcher.parse_failures.record(
                        "AntiGravitySessionWatcher",
                        None,
                        &format!(
                            "cannot read store {}, so the transcript beside it is read \
                             instead: {error}",
                            path.display()
                        ),
                    );
                    let records = overlay.records_from(next_index);
                    if !watcher.emit_store_records(records, skip_existing, &event_tx).await {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    exhausted = true;
                    watcher.store_read.store(true, Ordering::Release);
                }
                Ok(Err(error)) => {
                    // A live store may be mid-write or locked: retry.
                    warn!(
                        "AntiGravitySessionWatcher: cannot read store {}: {error}",
                        path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(join_error) => {
                    warn!("AntiGravitySessionWatcher: store read task failed: {join_error}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        }
    }

    /// A second handle on this watcher's state, for its watch task.
    fn sibling(&self) -> Self {
        Self {
            session_path: self.session_path.clone(),
            source: self.source,
            running: Arc::clone(&self.running),
            offset: Arc::clone(&self.offset),
            store_read: Arc::clone(&self.store_read),
            parse_failures: Arc::clone(&self.parse_failures),
            pairing: Arc::clone(&self.pairing),
            complete_read: self.complete_read,
            agent_type: self.agent_type.clone(),
            transcript_overlay: self.transcript_overlay,
            shutdown_tx: None,
        }
    }

    async fn watch_loop(
        watcher: AntiGravitySessionWatcher,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let session_path = watcher.session_path.clone();
        let running = watcher.running.clone();
        let offset = watcher.offset.clone();
        let parse_failures = Arc::clone(&watcher.parse_failures);

        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(Arc::clone(&parse_failures), "AntiGravitySessionWatcher");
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
                        "AntiGravitySessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "AntiGravitySessionWatcher: Error opening file: {} - {}",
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
                debug!("AntiGravitySessionWatcher: Starting from end at offset {pos}");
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
                warn!("AntiGravitySessionWatcher: Error seeking: {e}");
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    trace!(
                        "AntiGravitySessionWatcher: Read {bytes_read} bytes at offset {current_offset}"
                    );

                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        match watcher.parse_entry(line_offset, &json_line) {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                parse_failures.record(
                                    "AntiGravitySessionWatcher",
                                    Some(line_offset),
                                    &e,
                                );
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("AntiGravitySessionWatcher: Error reading file: {e}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("AntiGravitySessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

                            if let Ok(f) = open_session_file_async(&session_path).await {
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
impl Drop for AntiGravitySessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for AntiGravitySessionWatcher {
    fn agent_type(&self) -> AgentType {
        self.agent_type.clone()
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

        let watcher = self.sibling();
        match self.source {
            Source::Transcript => {
                tokio::spawn(Self::watch_loop(
                    watcher,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                ));
            }
            Source::Store(kind) => {
                tokio::spawn(Self::watch_store_loop(
                    watcher,
                    kind,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                ));
            }
        }

        debug!(
            "AntiGravitySessionWatcher: Started watching {}",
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
            "AntiGravitySessionWatcher: Stopped watching {}",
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

    /// A transcript is caught up at its end byte; a store once a poll found
    /// no step it had not read (its offset is a step index, not a byte).
    fn is_caught_up(&self) -> bool {
        match self.source {
            Source::Transcript => {
                super::byte_offset_reached_end(&self.session_path, self.current_offset())
            }
            Source::Store(_) => self.store_read.load(Ordering::Acquire),
        }
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user turn round-trips with agent type tagged, against the real
    /// USER_INPUT shape rather than the `{"type":"user"}` an earlier revision
    /// invented.
    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_parse_user_message() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-17T11:59:54Z","content":"<USER_REQUEST>\nhello world\n</USER_REQUEST>"}"#;

        let events = watcher.parse_entry_for_test(0, json).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].agent_type, AgentType::AntiGravity);
        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => assert_eq!(content, "hello world"),
            other => panic!("Expected UserMessage, got {other:?}"),
        }
    }

    /// Tool results are typed after the tool that produced them; agy has no
    /// single "tool result" discriminator and no tool-call id, so results pair
    /// with their call positionally.
    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_parse_tool_result() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"step_index":11,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-07-17T11:59:59Z","content":"the command completed successfully"}"#;

        let events = watcher.parse_entry_for_test(0, json).unwrap();
        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(content, "the command completed successfully");
                assert!(!is_error);
                // Correlates with the PLANNER_RESPONSE at the preceding index.
                assert_eq!(tool_id, "agy:10:0");
            }
            other => panic!("Expected ToolResult, got {other:?}"),
        }
    }

    /// ERROR_MESSAGE is a SYSTEM retry diagnostic without a tool-call identity;
    /// it must not fabricate a failed tool result for the preceding call.
    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_parse_error_entry() {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/antigravity-session-watcher");
        std::fs::create_dir_all(&log_dir).expect("create AntiGravity watcher test log directory");
        let log_path = log_dir.join(format!(
            "error-message-is-not-tool-result-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            b"parsing SYSTEM ERROR_MESSAGE retry diagnostic\n",
        )
        .expect("write AntiGravity watcher test log");
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"step_index":5,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-07-17T21:01:18Z","error":"invalid tool call","content":"Created At: ..."}"#;

        let events = watcher.parse_entry_for_test(0, json).unwrap();
        std::fs::write(&log_path, format!("projected_events={}\n", events.len()))
            .expect("write AntiGravity watcher result log");
        assert!(
            events.is_empty(),
            "SYSTEM retry diagnostics must not masquerade as tool results; log={}",
            log_path.display()
        );
    }

    /// M8: assistant turns must parse out of the real transcript shape —
    /// prose, reasoning, and calls all arrive on one PLANNER_RESPONSE line.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agy_parse_assistant_message() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let line = r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE",
            "status":"DONE","created_at":"2026-07-17T11:59:55Z",
            "content":"I will look for the file.","thinking":"Where is it?",
            "tool_calls":[{"name":"grep_search","args":{"Query":"\"needle\"","IsRegex":"false"}}]}"#
            .replace('\n', " ");

        let events = watcher.parse_entry_for_test(0, &line).expect("parses");
        let kinds: Vec<&SessionEntryType> = events.iter().map(|e| &e.entry_type).collect();

        // Reasoning is surfaced as thinking, not folded into the message.
        assert!(matches!(
            kinds[0],
            SessionEntryType::AgentMessage { is_thinking: true, content } if content == "Where is it?"
        ));
        assert!(matches!(
            kinds[1],
            SessionEntryType::AgentMessage { is_thinking: false, content }
                if content == "I will look for the file."
        ));
        // agy double-encodes arg values; the watcher must decode them.
        assert!(matches!(
            kinds[2],
            SessionEntryType::ToolUse { tool_name, args, .. }
                if tool_name == "grep_search"
                    && args["Query"] == "needle"
                    && args["IsRegex"] == false
        ));
    }

    /// USER_INPUT arrives wrapped in an envelope carrying a wall clock; a fork
    /// that replayed the metadata block would feed a stale clock back as user
    /// intent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agy_unwraps_user_request_envelope() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let line = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-17T11:59:54Z","content":"<USER_REQUEST>\nFix the bug\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-07-17T14:59:54+03:00\n</ADDITIONAL_METADATA>"}"#;

        let events = watcher.parse_entry_for_test(0, line).expect("parses");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0].entry_type,
            SessionEntryType::UserMessage { content } if content == "Fix the bug"
        ));
    }

    /// SYSTEM_MESSAGE is 60% of a real transcript. Emitting Unknown for it
    /// would bury genuinely unrecognized entries under tens of thousands of
    /// events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agy_ignores_prompt_scaffolding() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        for entry_type in ["SYSTEM_MESSAGE", "CHECKPOINT", "CONVERSATION_HISTORY"] {
            let line = format!(
                r#"{{"step_index":1,"source":"SYSTEM","type":"{entry_type}","status":"DONE","created_at":"2026-07-17T11:59:54Z","content":"scaffolding"}}"#
            );
            let events = watcher.parse_entry_for_test(0, &line).expect("parses");
            assert!(events.is_empty(), "{entry_type} must not emit an event");
        }
    }

    // -----------------------------------------------------------------------
    // FSA2m classes M4, M5 and M9
    // -----------------------------------------------------------------------

    use crate::agy_session::trajectory::fixture::{
        self as store_fixture, FixtureStep, source, status, step_type,
    };

    /// A per-test log under `target/test-logs/`, named after the test.
    struct TestLog {
        path: PathBuf,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/antigravity-session-watcher");
            std::fs::create_dir_all(&dir).expect("create test log directory");
            let path = dir.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                Uuid::new_v4()
            ));
            std::fs::write(&path, format!("{name}\n")).expect("create test log");
            Self { path }
        }

        fn note(&self, line: impl AsRef<str>) {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .expect("open test log");
            writeln!(file, "{}", line.as_ref()).expect("write test log");
        }

        fn hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", self.path.display())
        }
    }

    const M9_TRANSCRIPT: &str =
        include_str!("../../tests/fixtures/antigravity/m9-cleared-planner.jsonl.fixture");

    /// A short, comparable form of an entry.
    fn summarize(entry: &SessionEntryType) -> String {
        match entry {
            SessionEntryType::UserMessage { content } => format!("user:{content}"),
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => format!(
                "{}:{content}",
                if *is_thinking { "thinking" } else { "agent" }
            ),
            SessionEntryType::ToolUse {
                tool_name, tool_id, ..
            } => format!("call:{tool_name}:{}", tool_id.as_deref().unwrap_or("-")),
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => format!(
                "result:{tool_id}:{content}:{}",
                if *is_error { "error" } else { "ok" }
            ),
            SessionEntryType::SessionHeader { .. } => "header".to_string(),
            SessionEntryType::Unknown { description } => format!("unknown:{description}"),
        }
    }

    /// Read `path` once, completely, as `ah session-file` does.
    async fn read_all(path: &Path) -> Vec<SessionFileEvent> {
        let mut watcher = AntiGravitySessionWatcher::new(path.to_path_buf());
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::session_watchers::read_complete_session_file(&mut watcher),
        )
        .await
        .expect("the read finishes")
        .expect("the read succeeds")
    }

    /// `<root>/brain/<id>/…/transcript_full.jsonl` holding `content`.
    fn write_transcript(root: &Path, id: &str, content: &str) -> PathBuf {
        let logs = crate::agy_session::source::logs_dir_of_brain_dir(&root.join("brain").join(id));
        std::fs::create_dir_all(&logs).expect("create logs dir");
        let transcript = logs.join("transcript_full.jsonl");
        std::fs::write(&transcript, content).expect("write transcript");
        transcript
    }

    /// The database steps of the M9 fixture: only step 5, the grep result
    /// whose planner step was cleared, names its call.
    fn m9_database_steps() -> Vec<FixtureStep> {
        (0..7)
            .map(|index| FixtureStep {
                step_type: if index == 5 {
                    step_type::GREP_SEARCH
                } else {
                    step_type::SYSTEM_MESSAGE
                },
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_767_323_045 + index,
                answers: (index == 5).then(|| {
                    (
                        "call-grep".to_string(),
                        "grep_search".to_string(),
                        r#"{"Query":"widget"}"#.to_string(),
                    )
                }),
                ..FixtureStep::default()
            })
            .collect()
    }

    /// M9 (failed before the fix: the cleared planner step converted to
    /// `Unknown`, and the grep result after it to an orphan): a planner step
    /// whose content `agy` cleared converts to nothing, and the result of
    /// the call it made pairs with the call the conversation database
    /// records on the result's step.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn m9_cleared_planner_steps_call_is_recovered_from_the_database() {
        let log = TestLog::new("m9-cleared-planner-recovered");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("antigravity-cli");
        let id = "71111111-2222-4333-8444-555555555555";
        let transcript = write_transcript(&root, id, M9_TRANSCRIPT);
        store_fixture::write_database(
            &root.join("conversations").join(format!("{id}.db")),
            id,
            &m9_database_steps(),
        );

        let events = read_all(&transcript).await;
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "user:List the widgets",
                "agent:Listing.",
                "call:list_dir:agy:2:0",
                "result:agy:2:0:a.txt\nb.txt:ok",
                "call:grep_search:agy:5:0:recorded",
                "result:agy:5:0:recorded:a.txt:1: widget:ok",
                "agent:Two widgets.",
            ],
            "{}",
            log.hint()
        );
        // The original step times are kept.
        assert_eq!(
            events[0].detected_at.to_rfc3339(),
            "2026-01-02T03:04:05+00:00"
        );
    }

    /// M9: without a database the transcript still converts, and the result
    /// whose call was cleared is kept as a result without its call.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn m9_without_a_database_the_result_is_kept_without_its_call() {
        let log = TestLog::new("m9-cleared-planner-no-database");
        let dir = tempfile::tempdir().expect("tempdir");
        let transcript = write_transcript(
            &dir.path().join("antigravity-cli"),
            "81111111-2222-4333-8444-555555555555",
            M9_TRANSCRIPT,
        );
        let events = read_all(&transcript).await;
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert!(
            summary.contains(&"result:agy:4:0:a.txt:1: widget:ok".to_string())
                && !summary.iter().any(|entry| entry.starts_with("unknown:")),
            "{}",
            log.hint()
        );
    }

    /// M9: every step type that converts to nothing names its reason, and
    /// the cleared planner step is one of them, not `Unknown`.
    #[test]
    #[serial_test::parallel(env)]
    fn m9_skipped_steps_name_their_reason() {
        let log = TestLog::new("m9-skipped-steps-name-their-reason");
        let reason = |line: &str| {
            AntiGravitySessionWatcher::no_event_reason(&serde_json::from_str(line).unwrap())
                .map(AntiGravityNoEventReason::as_str)
        };
        let lines: Vec<&str> = M9_TRANSCRIPT.lines().collect();
        assert_eq!(reason(lines[1]), Some("prior-conversation-digest"));
        assert_eq!(reason(lines[4]), Some("empty-step"));
        assert_eq!(reason(lines[2]), None);
        assert_eq!(
            reason(
                r#"{"step_index":9,"source":"SYSTEM","type":"EPHEMERAL_MESSAGE","status":"DONE"}"#
            ),
            Some("injected-context")
        );
        assert_eq!(
            reason(
                r#"{"step_index":9,"source":"USER_EXPLICIT","type":"CODE_ACKNOWLEDGEMENT","status":"DONE","accepted":true}"#
            ),
            Some("code-acknowledgement")
        );
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let events = watcher.parse_entry_for_test(0, lines[4]).expect("parses");
        log.note(format!("cleared planner step -> {} events", events.len()));
        assert!(
            events.is_empty(),
            "a cleared planner step converts to nothing; {}",
            log.hint()
        );
    }

    /// FSA2m class M7: a `RETRIEVE_MEMORY` step (Windsurf's Cascade records
    /// one whenever its memory system is consulted; its payload, step field
    /// 43, holds counts and no text) is context the harness injects, named
    /// as such, and converts to nothing rather than `Unknown`.
    #[test]
    #[serial_test::parallel(env)]
    fn m7_retrieve_memory_steps_are_injected_context() {
        let line = r#"{"step_index":4,"source":"SYSTEM","type":"RETRIEVE_MEMORY","status":"DONE","record_origin":"conversation-protobuf"}"#;
        assert_eq!(
            AntiGravitySessionWatcher::no_event_reason(&serde_json::from_str(line).unwrap())
                .map(AntiGravityNoEventReason::as_str),
            Some("injected-context")
        );
        let watcher = AntiGravitySessionWatcher::for_windsurf(PathBuf::from("cascade.pb"));
        assert!(
            watcher.parse_entry_for_test(0, line).expect("parses").is_empty(),
            "a memory retrieval converts to nothing"
        );
    }

    /// FSA2 round E (FSA1 class 10): the system steps that FSA1 found
    /// converting to nothing without a reason now name one, so the audit
    /// counts them as `ignored`. An `ERROR_MESSAGE` that answers a call is
    /// the call's failed result, and names none.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_system_checkpoint_and_error_steps_name_their_reason() {
        let reason = |line: &str| {
            AntiGravitySessionWatcher::no_event_reason(&serde_json::from_str(line).unwrap())
                .map(AntiGravityNoEventReason::as_str)
        };
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        for (line, expected) in [
            (
                r#"{"step_index":1,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"x"}"#,
                "injected-context",
            ),
            (
                r#"{"step_index":2,"source":"SYSTEM","type":"CHECKPOINT","status":"DONE","content":"x"}"#,
                "compaction-summary",
            ),
            (
                r#"{"step_index":3,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"x"}"#,
                "error-notice",
            ),
        ] {
            assert_eq!(reason(line), Some(expected), "{line}");
            assert!(
                watcher.parse_entry_for_test(0, line).expect("parses").is_empty(),
                "a step with a reason converts to nothing: {line}"
            );
        }
        assert_eq!(
            reason(
                r#"{"step_index":4,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"x","tool_call":{"id":"c1","name":"run_command"}}"#
            ),
            None,
            "a failed result converts"
        );
    }

    /// A planner step with two calls: its results take the calls in order,
    /// each under its own positional ID.
    #[test]
    #[serial_test::parallel(env)]
    fn results_take_a_multi_call_steps_calls_in_order() {
        let log = TestLog::new("results-take-multi-call-steps-calls-in-order");
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let lines = [
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"view_file","args":{}},{"name":"grep_search","args":{}}]}"#,
            r#"{"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"x"}"#,
            r#"{"step_index":5,"source":"MODEL","type":"VIEW_FILE","status":"DONE","content":"one"}"#,
            r#"{"step_index":6,"source":"MODEL","type":"GREP_SEARCH","status":"DONE","content":"two"}"#,
        ];
        let summary: Vec<String> = lines
            .iter()
            .flat_map(|line| watcher.parse_entry_for_test(0, line).expect("parses"))
            .map(|event| summarize(&event.entry_type))
            .collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "call:view_file:agy:3:0",
                "call:grep_search:agy:3:1",
                "result:agy:3:0:one:ok",
                "result:agy:3:1:two:ok",
            ],
            "{}",
            log.hint()
        );
    }

    /// A result after a cleared planner step answers that step's lost call,
    /// not a call an earlier planner step left pending (a command still
    /// running): without a database it is kept without its call, and the
    /// earlier call stays unanswered rather than taking a result that is not
    /// its own.
    #[test]
    #[serial_test::parallel(env)]
    fn a_result_after_a_cleared_planner_step_takes_no_earlier_call() {
        let log = TestLog::new("result-after-cleared-planner-takes-no-earlier-call");
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let lines = [
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"view_file","args":{}},{"name":"run_command","args":{}}]}"#,
            r#"{"step_index":4,"source":"MODEL","type":"VIEW_FILE","status":"DONE","content":"one"}"#,
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"CLEARED"}"#,
            r#"{"step_index":6,"source":"MODEL","type":"GREP_SEARCH","status":"DONE","content":"hit"}"#,
        ];
        let summary: Vec<String> = lines
            .iter()
            .flat_map(|line| watcher.parse_entry_for_test(0, line).expect("parses"))
            .map(|event| summarize(&event.entry_type))
            .collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "call:view_file:agy:3:0",
                "call:run_command:agy:3:1",
                "result:agy:3:0:one:ok",
                "result:agy:5:0:hit:ok",
            ],
            "{}",
            log.hint()
        );
    }

    /// A complete read of a store that cannot be read (a `.pb` not sealed
    /// with the language server's key) ends with an error instead of
    /// retrying the store forever.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_complete_read_of_an_undecryptable_store_fails_instead_of_waiting() {
        let log = TestLog::new("complete-read-of-undecryptable-store");
        let dir = tempfile::tempdir().expect("tempdir");
        let pb = dir
            .path()
            .join("antigravity-ide")
            .join("conversations")
            .join("c1111111-2222-4333-8444-555555555555.pb");
        std::fs::create_dir_all(pb.parent().expect("parent")).expect("mkdir");
        std::fs::write(&pb, [0x5a_u8; 96]).expect("write");
        let mut watcher = AntiGravitySessionWatcher::new(pb);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::session_watchers::read_complete_session_file(&mut watcher),
        )
        .await;
        log.note(format!("{result:?}"));
        assert!(
            matches!(result, Ok(Err(SessionWatcherError::Stopped))),
            "{}",
            log.hint()
        );
    }

    /// FSA2m, m1-mini: a `BROWSER_SUBAGENT` step is the result of the
    /// planner step's `browser_subagent` call (the browser sub-agent's
    /// report), as `INVOKE_SUBAGENT` is of `invoke_subagent`. Synthetic
    /// steps in the transcript shape the audit found. Before the fix the
    /// step was `Unknown` and the call stayed unanswered.
    #[test]
    #[serial_test::parallel(env)]
    fn fsa2m_a_browser_subagent_step_answers_its_call() {
        let log = TestLog::new("browser-subagent-step-answers-its-call");
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let lines = [
            r#"{"step_index":11,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-01T00:00:00Z","content":"Checking the page.","tool_calls":[{"name":"browser_subagent","args":{"Task":"\"Open the demo page\""}}]}"#,
            r#"{"step_index":12,"source":"MODEL","type":"BROWSER_SUBAGENT","status":"DONE","created_at":"2026-11-01T00:00:05Z","content":"The demo page shows one heading."}"#,
        ];
        let summary: Vec<String> = lines
            .iter()
            .flat_map(|line| watcher.parse_entry_for_test(0, line).expect("parses"))
            .map(|event| summarize(&event.entry_type))
            .collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "agent:Checking the page.",
                "call:browser_subagent:agy:11:0",
                "result:agy:11:0:The demo page shows one heading.:ok",
            ],
            "{}",
            log.hint()
        );
        let record: Value = serde_json::from_str(lines[1]).expect("JSON");
        assert!(AntiGravitySessionWatcher::no_event_reason(&record).is_none());
    }

    /// A tool step the user ran in the IDE answers no call; it is an
    /// execution of its own, not an orphan.
    #[test]
    #[serial_test::parallel(env)]
    fn a_user_run_tool_step_is_its_own_execution() {
        let log = TestLog::new("user-run-tool-step-is-its-own-execution");
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let line = r#"{"step_index":8,"source":"USER_EXPLICIT","type":"RUN_COMMAND","status":"DONE","content":"ls\na.txt"}"#;
        let summary: Vec<String> = watcher
            .parse_entry_for_test(0, line)
            .expect("parses")
            .iter()
            .map(|event| summarize(&event.entry_type))
            .collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "call:run_command:agy:8:0:user",
                "result:agy:8:0:user:ls\na.txt:ok"
            ],
            "{}",
            log.hint()
        );
    }

    /// The conversation of the trajectory-store tests: a prompt, a planner
    /// step with one call and its answer, a cleared planner step whose call
    /// only its answer records, that answer, an injected digest, and a
    /// sub-agent dispatch.
    fn store_conversation() -> Vec<FixtureStep> {
        let s = str::to_string;
        vec![
            FixtureStep {
                step_type: step_type::USER_INPUT,
                status: status::DONE,
                source: source::USER_EXPLICIT,
                created_at: 1_700_000_000,
                user_query: Some(s("Find the widget")),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_700_000_001,
                planner: Some((
                    s("Looking."),
                    s("Where?"),
                    vec![(
                        s("call-1"),
                        s("view_file"),
                        s(r#"{"AbsolutePath":"/w/a.txt"}"#),
                    )],
                )),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::VIEW_FILE,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_700_000_002,
                answers: Some((
                    s("call-1"),
                    s("view_file"),
                    s(r#"{"AbsolutePath":"/w/a.txt"}"#),
                )),
                view_file: Some((s("file:///w/a.txt"), s("widget = 1"))),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: status::CLEARED,
                source: source::MODEL,
                created_at: 1_700_000_003,
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::RUN_COMMAND,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_700_000_004,
                answers: Some((s("call-2"), s("run_command"), s(r#"{"CommandLine":"ls"}"#))),
                run_command: Some((s("ls"), s("a.txt"), 0)),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::CONVERSATION_HISTORY,
                status: status::DONE,
                source: source::SYSTEM,
                created_at: 1_700_000_005,
                conversation_history: Some(s("digest of an earlier conversation")),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::INVOKE_SUBAGENT,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_700_000_006,
                answers: Some((s("call-3"), s("invoke_subagent"), s(r#"{"Name":"helper"}"#))),
                invoke_subagent: Some((
                    s("helper"),
                    s("Check b.txt"),
                    vec![s("91111111-2222-4333-8444-555555555555")],
                )),
                ..FixtureStep::default()
            },
        ]
    }

    /// The events every store test expects of [`store_conversation`].
    fn expected_store_events() -> Vec<String> {
        [
            "user:Find the widget",
            "thinking:Where?",
            "agent:Looking.",
            "call:view_file:call-1",
            "result:call-1:file:///w/a.txt\nwidget = 1:ok",
            "call:run_command:call-2",
            "result:call-2:ls\na.txt\nExit code: 0:ok",
            "call:invoke_subagent:call-3",
            "result:call-3:helper\nCheck b.txt\nSub-agent conversation: \
             91111111-2222-4333-8444-555555555555:ok",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    }

    /// M5 (failed before the fix: a `.db` was refused as a transcript): a
    /// conversation with only its database converts from the database, with
    /// the store's call IDs, the cleared planner step's call taken from its
    /// answer, and the original step times.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn m5_a_database_only_conversation_converts_from_its_steps() {
        let log = TestLog::new("m5-database-only");
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "a1111111-2222-4333-8444-555555555555";
        let db = dir.path().join("antigravity").join("conversations").join(format!("{id}.db"));
        store_fixture::write_database(&db, id, &store_conversation());

        let events = read_all(&db).await;
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(summary, expected_store_events(), "{}", log.hint());
        assert_eq!(events[0].detected_at.timestamp(), 1_700_000_000);
        // Each event carries the rendered step it came from.
        assert!(events.iter().all(|event| {
            event
                .raw_json
                .as_deref()
                .is_some_and(|raw| raw.contains("\"record_origin\":\"conversation-database\""))
        }));
    }

    /// M4 (failed before the fix: a `.pb` was never read): the IDE's sealed
    /// trajectory converts like a database.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn m4_a_sealed_ide_trajectory_converts_from_its_steps() {
        let log = TestLog::new("m4-sealed-trajectory");
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "b1111111-2222-4333-8444-555555555555";
        let pb = dir
            .path()
            .join("antigravity-ide")
            .join("conversations")
            .join(format!("{id}.pb"));
        store_fixture::write_protobuf(&pb, id, Some("file:///w"), &store_conversation());

        let events = read_all(&pb).await;
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(summary, expected_store_events(), "{}", log.hint());
    }

    // -----------------------------------------------------------------------
    // FSA2m residual: a store read with its lossy transcript
    // -----------------------------------------------------------------------

    /// The store steps of a conversation `agy` partly cleared: the prompt,
    /// the planner step and the file read lost their payloads (`CLEARED`);
    /// the read still names its call.
    fn cleared_store_steps() -> Vec<FixtureStep> {
        let step = |step_type: i32, status: i32, source: i32, offset: i64| FixtureStep {
            step_type,
            status,
            source,
            created_at: 1_700_000_000 + offset,
            ..FixtureStep::default()
        };
        vec![
            step(
                step_type::USER_INPUT,
                status::CLEARED,
                source::USER_EXPLICIT,
                0,
            ),
            step(
                step_type::PLANNER_RESPONSE,
                status::CLEARED,
                source::MODEL,
                1,
            ),
            FixtureStep {
                answers: Some((
                    "call-view".to_string(),
                    "view_file".to_string(),
                    r#"{"AbsolutePath":"/w/notes.txt"}"#.to_string(),
                )),
                ..step(step_type::VIEW_FILE, status::CLEARED, source::MODEL, 2)
            },
            FixtureStep {
                planner: Some(("Done.".to_string(), String::new(), Vec::new())),
                ..step(step_type::PLANNER_RESPONSE, status::DONE, source::MODEL, 3)
            },
        ]
    }

    /// The lossy transcript of the same conversation: it still holds what
    /// the store cleared (the file content elided, as `truncated_fields`
    /// says), and one step the store does not hold yet.
    const CLEARED_STORE_TRANSCRIPT: &str = concat!(
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2023-11-14T22:13:20Z","content":"<USER_REQUEST>\nShow the notes\n</USER_REQUEST>"}"#,
        "\n",
        r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2023-11-14T22:13:21Z","thinking":"Reading the notes.","tool_calls":[{"name":"view_file","args":{"AbsolutePath":"\"/w/notes.txt\""}}]}"#,
        "\n",
        r#"{"step_index":2,"source":"MODEL","type":"VIEW_FILE","status":"RUNNING","created_at":"2023-11-14T22:13:22Z"}"#,
        "\n",
        r#"{"step_index":2,"source":"MODEL","type":"VIEW_FILE","status":"DONE","created_at":"2023-11-14T22:13:22Z","content":"notes, cut","truncated_fields":["content"]}"#,
        "\n",
        r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2023-11-14T22:13:23Z","content":"Done."}"#,
        "\n",
        r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2023-11-14T22:13:24Z","content":"A step the store lags behind."}"#,
        "\n",
    );

    /// `<root>/brain/<id>/…/transcript.jsonl` (the lossy one) holding
    /// `content`.
    fn write_lossy_transcript(root: &Path, id: &str, content: &str) -> PathBuf {
        let logs = crate::agy_session::source::logs_dir_of_brain_dir(&root.join("brain").join(id));
        std::fs::create_dir_all(&logs).expect("create logs dir");
        let transcript = logs.join("transcript.jsonl");
        std::fs::write(&transcript, content).expect("write transcript");
        transcript
    }

    /// FSA2m residual (failed before the fix: the cleared prompt, thinking
    /// and file content were lost, and the transcript-only step with them):
    /// a store read next to its lossy transcript keeps the store's steps,
    /// call IDs and times, and takes from the transcript what the store
    /// cleared and the step it does not hold. The cleared planner step's
    /// call is not announced twice: the store names it on the file read.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_store_is_filled_from_the_transcript_beside_it() {
        let log = TestLog::new("store-filled-from-lossy-transcript");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("antigravity");
        let id = "d1111111-2222-4333-8444-555555555555";
        write_lossy_transcript(&root, id, CLEARED_STORE_TRANSCRIPT);
        let db = root.join("conversations").join(format!("{id}.db"));
        store_fixture::write_database(&db, id, &cleared_store_steps());

        let events = read_all(&db).await;
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "user:Show the notes",
                "thinking:Reading the notes.",
                "call:view_file:call-view",
                "result:call-view:notes, cut:ok",
                "agent:Done.",
                "agent:A step the store lags behind.",
            ],
            "{}",
            log.hint()
        );
        assert_eq!(events[0].detected_at.timestamp(), 1_700_000_000);
        // Compared as JSON values: the key order of the serialized record
        // depends on serde_json's map (`preserve_order` is unified in by other
        // crates of a combined build).
        let raw = |index: usize| events[index].raw_json.as_deref().unwrap_or_default();
        let record = |index: usize| -> serde_json::Value {
            serde_json::from_str(raw(index)).unwrap_or_else(|error| {
                panic!("raw record {index} is JSON: {error}; {}", raw(index))
            })
        };
        let filled = record(3);
        assert!(
            filled["transcript_fill"]
                == serde_json::json!({"fields": ["content"], "file": "transcript.jsonl"})
                && filled["truncated_fields"] == serde_json::json!(["content"])
                && filled["record_origin"] == "conversation-database",
            "{}; {}",
            raw(3),
            log.hint()
        );
        assert_eq!(
            record(5)["record_origin"],
            "transcript",
            "{}; {}",
            raw(5),
            log.hint()
        );
    }

    /// FSA2m residual (failed before the fix: only the store's own data
    /// root was searched for its transcript, so the cleared prompt, thinking
    /// and file content were lost): a store in the IDE's root is filled from
    /// the lossy transcript the CLI wrote in its own root.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_store_is_filled_from_the_transcript_in_another_root() {
        let log = TestLog::new("store-filled-across-roots");
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "d2111111-2222-4333-8444-555555555555";
        write_lossy_transcript(
            &dir.path().join("antigravity-cli"),
            id,
            CLEARED_STORE_TRANSCRIPT,
        );
        let db = dir
            .path()
            .join("antigravity-ide")
            .join("conversations")
            .join(format!("{id}.db"));
        store_fixture::write_database(&db, id, &cleared_store_steps());

        let events = read_all(&db).await;
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "user:Show the notes",
                "thinking:Reading the notes.",
                "call:view_file:call-view",
                "result:call-view:notes, cut:ok",
                "agent:Done.",
                "agent:A step the store lags behind.",
            ],
            "{}",
            log.hint()
        );
    }

    /// FSA2m residual (failed before the fix: a recorded call that matched
    /// neither its executing step, its arguments nor a unique tool name
    /// accounted for no transcript call, so both calls were regained and the
    /// recorded one was announced a third time by its own step): a cleared
    /// planner step made two `run_command` calls, the transcript lags the
    /// store by the second call's step (so position says nothing), and the
    /// store records the second call with arguments rendered unlike the
    /// transcript's. The recorded call accounts for one of the two, so each
    /// call is announced exactly once.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_call_matched_by_nothing_exact_is_still_announced_once() {
        let log = TestLog::new("store-call-announced-once");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("antigravity");
        let id = "d3111111-2222-4333-8444-555555555555";
        write_lossy_transcript(
            &root,
            id,
            concat!(
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nRun both\n</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"a\""}},{"name":"run_command","args":{"CommandLine":"\"b\""}}]}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","content":"a out"}"#,
                "\n",
            ),
        );
        let step = |step_type: i32, status: i32, source: i32, offset: i64| FixtureStep {
            step_type,
            status,
            source,
            created_at: 1_700_000_000 + offset,
            ..FixtureStep::default()
        };
        let db = root.join("conversations").join(format!("{id}.db"));
        store_fixture::write_database(
            &db,
            id,
            &[
                step(
                    step_type::USER_INPUT,
                    status::CLEARED,
                    source::USER_EXPLICIT,
                    0,
                ),
                step(
                    step_type::PLANNER_RESPONSE,
                    status::CLEARED,
                    source::MODEL,
                    1,
                ),
                step(step_type::RUN_COMMAND, status::CLEARED, source::MODEL, 2),
                FixtureStep {
                    answers: Some((
                        "call-b".to_string(),
                        "run_command".to_string(),
                        r#"{"CommandLine":"\"b\"","Cwd":"\"/w\""}"#.to_string(),
                    )),
                    ..step(step_type::RUN_COMMAND, status::CLEARED, source::MODEL, 3)
                },
            ],
        );

        let events = read_all(&db).await;
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "user:Run both",
                "call:run_command:agy:1:0",
                "result:agy:1:0:a out:ok",
                "call:run_command:call-b",
                "result:call-b::ok",
            ],
            "{}",
            log.hint()
        );
        // The regained call is the one the store does not record, `a`
        // (counting by name alone regained `b` and paired it with `a`'s
        // result).
        assert!(
            matches!(
                &events[1].entry_type,
                SessionEntryType::ToolUse { args, .. } if args["CommandLine"] == "a"
            ),
            "{:?}; {}",
            events[1].entry_type,
            log.hint()
        );
    }

    /// A store that cannot be read does not lose the conversation (failed
    /// before the fix: the read ended with an error): the transcript beside
    /// it is read instead, and the store's failure is counted.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unreadable_store_falls_back_to_the_transcript_beside_it() {
        let log = TestLog::new("unreadable-store-falls-back-to-transcript");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("antigravity");
        let id = "e1111111-2222-4333-8444-555555555555";
        write_lossy_transcript(&root, id, CLEARED_STORE_TRANSCRIPT);
        let db = root.join("conversations").join(format!("{id}.db"));
        std::fs::create_dir_all(db.parent().expect("parent")).expect("mkdir");
        std::fs::write(&db, [0x5a_u8; 4096]).expect("write");

        let mut watcher = AntiGravitySessionWatcher::new(db);
        let failures = watcher.entry_parse_failures().expect("counted");
        let events = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            crate::session_watchers::read_complete_session_file(&mut watcher),
        )
        .await
        .expect("the read finishes")
        .expect("the read succeeds");
        let summary: Vec<String> = events.iter().map(|e| summarize(&e.entry_type)).collect();
        log.note(format!("{summary:#?}"));
        assert_eq!(
            summary,
            vec![
                "user:Show the notes",
                "thinking:Reading the notes.",
                "call:view_file:agy:1:0",
                "result:agy:1:0:notes, cut:ok",
                "agent:Done.",
                "agent:A step the store lags behind.",
            ],
            "{}",
            log.hint()
        );
        assert_eq!(failures.count(), 1, "{}", log.hint());
    }
}
