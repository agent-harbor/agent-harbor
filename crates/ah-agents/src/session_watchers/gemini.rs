// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gemini CLI Session File Watcher
//!
//! This module provides [`GeminiSessionWatcher`] for monitoring Gemini CLI
//! session files and parsing new entries as they are written.
//!
//! # Session File Location
//!
//! Gemini CLI persists a full, resumable conversation record (the "auto
//! session") as JSONL at:
//!
//! ```text
//! ~/.gemini/tmp/<projId>/chats/session-<ts>-<id>.jsonl
//! ```
//!
//! `<projId>` is a per-project identifier under the global gemini temp dir
//! (`~/.gemini/tmp`). The read watcher does not need to compute `<projId>`; it
//! watches whatever concrete `session-*.jsonl` path it is handed.
//!
//! # Entry Format (empirically confirmed against Gemini CLI 0.43.0 / 0.47.0 /
//! 0.50.0, plus the `third-party/gemini-cli` source)
//!
//! The first line is a metadata object (a partial `ConversationRecord`:
//! `sessionId`, `projectHash`, `startTime`, `lastUpdated`, …). Each subsequent
//! line is a `MessageRecord`:
//!
//! - `{"id":"…","type":"user","content":<PartListUnion>,"timestamp":"…"}`
//! - `{"id":"…","type":"gemini","content":<PartListUnion>,
//!    "toolCalls":[{"id":"…","name":"run_shell_command","args":{…},
//!                  "result":<PartListUnion|string>,"status":"success",…}],
//!    "timestamp":"…"}`
//! - `{"id":"…","type":"info"|"error"|"warning",…}` — non-conversational, skipped.
//!
//! Gemini CLI 0.6x also appends bookkeeping records to the log, which it
//! replays on resume: `{"$set":{…}}` metadata updates (`lastUpdated` after
//! every message), `{"$rewindTo":"<id>"}` rewinds and `{"$patch":{…}}` history
//! rewrites; and it appends a message again, under the same `id`, when it adds
//! its token counts or tool calls. [`GeminiRecordReader`] converts a file's
//! records in order, what each message adds only once, and names the reason
//! a record converts to no conversation event ([`GeminiNoEventReason`]); a
//! rewind or a history rewrite is handed on as an `Unknown` marker that keeps
//! its raw line, and the messages it drops convert anew when Gemini CLI
//! appends them again. A pre-0.4x session is one
//! `session-<ts>-<id>.json` document instead
//! ([`legacy_session_document_records`]).
//!
//! `content` is a `@google/genai` `PartListUnion`: a bare string, a single
//! `Part`, or an array of `Part`s. A gemini message can carry BOTH text
//! (`content`) and `toolCalls[]`, so a single line can expand into an agent
//! message, one or more tool uses, and their tool results — exactly the events a
//! [`crate::gemini_session::GeminiSessionWriter`]-synthesized file round-trips.
//!
//! This is the same native record Gemini CLI reconstructs on
//! `gemini --resume <session-id>` (its
//! `convertSessionToClientHistory` rebuilds `functionCall`/`functionResponse`
//! parts from `toolCalls[]`), so the format the watcher reads is the format the
//! agent actually resumes from.
//!
//! # References
//!
//! - Gemini CLI: https://github.com/google-gemini/gemini-cli
//!   (`packages/core/src/services/chatRecordingService.ts`,
//!   `packages/core/src/utils/sessionUtils.ts`)

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IncrementalJsonlParser, JsonlFramingLimits,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherResult, TailWake,
    prefix_seed_start, read_bounded,
};

/// Flatten a `@google/genai` `PartListUnion` value into plain text.
///
/// Handles the three shapes gemini persists: a bare string, a single `Part`
/// object (`{"text":"…"}`), or an array of parts. Only `text` parts contribute;
/// `functionCall`/`functionResponse`/`thought` parts are handled by the caller
/// (via `toolCalls[]`) and are not folded into the text.
pub(crate) fn part_list_to_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Object(_) => {
                    item.get("text").and_then(|t| t.as_str()).map(|s| s.to_string())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(""),
        serde_json::Value::Object(_) => {
            value.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string()
        }
        _ => String::new(),
    }
}

/// Flatten a `toolCall.result` value (a `PartListUnion`, a string, or an object
/// with `response.output`) into plain text for the [`SessionEntryType::ToolResult`].
fn tool_result_to_text(value: &serde_json::Value) -> String {
    // A structured functionResponse-style object: `{response:{output:"…"}}`.
    if let Some(output) =
        value.get("response").and_then(|r| r.get("output")).and_then(|o| o.as_str())
    {
        return output.to_string();
    }
    let text = part_list_to_text(value);
    if text.is_empty() && !value.is_null() {
        // Fall back to the compact JSON so non-text results are not silently lost.
        value.to_string()
    } else {
        text
    }
}

/// Why a Gemini CLI record deliberately converts to no conversation event.
///
/// Every variant is a decision recorded in
/// `specs/3rd-Party-Agents/Gemini-CLI.md` ("Session file records").
/// [`GeminiSessionWatcher::no_event_reason`] names it for one record, so
/// that the import audit can tell a record skipped by design from a lost
/// one. Most such records convert to no event at all; a rewind and a
/// history rewrite, which change what Gemini CLI resumes, are handed on as
/// an `Unknown` event that keeps the raw line ([`GeminiRecord::Carried`]),
/// as Codex's `thread_rolled_back` is (`specs/Native-Session-Migration.md`,
/// "Records not converted by design").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeminiNoEventReason {
    /// `{"$set":{…}}` (`MetadataUpdateRecord`), or a metadata record after
    /// the first line: `lastUpdated`, `summary`, `directories`,
    /// `memoryScratchpad` and the other `ConversationRecord` fields but
    /// `messages`. Session metadata, not a turn.
    MetadataUpdate,
    /// `{"$rewindTo":"<message id>"}` (`RewindRecord`): the user rewound the
    /// conversation to before that message, which Gemini CLI drops, with
    /// every message after it, when it resumes the session. The rewound
    /// turns happened and stay in the archive; the marker is carried so that
    /// the archive says where the resumed history was cut. A message Gemini
    /// CLI appends under a rewound-away id afterwards is a new message, and
    /// converts in full.
    Rewind,
    /// `{"$patch":{…}}` (`MessagePatchRecord`): Gemini CLI's history sync
    /// rewrote earlier messages in place (tool-output masking, compression)
    /// or dropped or reordered them. The originals already converted with
    /// their full content, and the marker is carried. A result the patch
    /// gives a call that had none converts; a message it drops that Gemini
    /// CLI appends again later converts in full.
    HistoryRewrite,
    /// A `MessageRecord` whose `id` an earlier record already converted:
    /// Gemini CLI appends a message again whenever it adds to it (its token
    /// counts, its tool calls). Only what it adds converts; this one added
    /// nothing new (token counts, which no event carries, stay in the raw
    /// record).
    MessageUpdate,
    /// An `info`, `warning` or `error` message: a notice Gemini CLI showed in
    /// its UI (a cancelled request, an API error), which is neither the
    /// user's nor the model's turn, and which Gemini CLI itself leaves out of
    /// the history it resumes.
    Notice,
    /// A `user` or `gemini` message with no text and no tool call.
    EmptyMessage,
}

impl GeminiNoEventReason {
    /// A stable kebab-case name, for reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MetadataUpdate => "metadata-update",
            Self::Rewind => "rewind",
            Self::HistoryRewrite => "history-rewrite",
            Self::MessageUpdate => "message-update",
            Self::Notice => "notice",
            Self::EmptyMessage => "empty-message",
        }
    }
}

/// What one Gemini CLI record converts to.
#[derive(Debug, Clone)]
pub enum GeminiRecord {
    /// The record's events, never empty.
    Entries(Vec<SessionEntryType>),
    /// The record converts to no event, by design.
    NoEvent(GeminiNoEventReason),
    /// The record converts to no conversation event, by design, and is
    /// handed on as this `Unknown` event, which keeps its raw line, because
    /// it changes the history Gemini CLI resumes (a rewind, a history
    /// rewrite).
    Carried(GeminiNoEventReason, SessionEntryType),
}

impl GeminiRecord {
    /// The record's events: none for a [`Self::NoEvent`], the `Unknown`
    /// marker for a [`Self::Carried`].
    pub fn entries(self) -> Vec<SessionEntryType> {
        match self {
            Self::Entries(entries) => entries,
            Self::NoEvent(_) => Vec::new(),
            Self::Carried(_, marker) => vec![marker],
        }
    }

    /// Why the record converts to no conversation event, `None` when it
    /// converts.
    pub fn no_event_reason(&self) -> Option<GeminiNoEventReason> {
        match self {
            Self::Entries(_) => None,
            Self::NoEvent(reason) | Self::Carried(reason, _) => Some(*reason),
        }
    }
}

/// What a [`GeminiRecordReader`] already converted of one message.
#[derive(Debug, Default)]
struct ConvertedMessage {
    /// The text last converted, if any.
    text: Option<String>,
    tool_uses: HashSet<String>,
    tool_results: HashSet<String>,
}

/// Converts the records of one Gemini CLI session file, in order.
///
/// A session file is an append-only log that Gemini CLI replays to rebuild
/// the conversation (`loadConversationRecord` in
/// `packages/core/src/services/chatRecordingService.ts`,
/// <https://github.com/google-gemini/gemini-cli>, 0.64.0). Its records are,
/// in the order Gemini CLI tells them apart:
///
/// - `{"$rewindTo": id}`, `{"$patch": {…}}`: rewinds and history rewrites
///   ([`GeminiNoEventReason`]);
/// - a `MessageRecord` (a string `id`): `user`, `gemini` (with `toolCalls`),
///   or an `info`/`warning`/`error` notice. A record whose `id` is in the
///   history already is the same message appended again with more in it
///   (Gemini CLI replaces the message with it);
/// - `{"$set": {…}}`: a metadata update, which in a pre-0.4x file may carry
///   the whole history as `messages`;
/// - a metadata record (`sessionId` and `projectHash`), the file's first line.
///
/// The reader keeps what it converted of each message of the history Gemini
/// CLI would resume, in that history's order, so a message appended again
/// yields only what is new in it (a changed text, its new tool calls and
/// results) and a rewritten history never converts twice. A rewind, a
/// patch's `removeIds` or a `$set` history drops messages from that history
/// as Gemini CLI does, so a message appended under such an id afterwards
/// converts in full.
#[derive(Debug, Default)]
pub struct GeminiRecordReader {
    messages: HashMap<String, ConvertedMessage>,
    /// The ids of `messages`, in the order of Gemini CLI's history (a
    /// JavaScript `Map`'s insertion order: a message appended again keeps
    /// its place).
    order: Vec<String>,
    records_read: u64,
}

impl GeminiRecordReader {
    /// Convert one JSONL line. A line that is not JSON converts to nothing:
    /// the import's own scan counts it as malformed.
    pub fn read_line(&mut self, json_line: &str) -> GeminiRecord {
        match serde_json::from_str::<serde_json::Value>(json_line) {
            Ok(value) => self.read(&value),
            Err(_) => {
                self.records_read += 1;
                GeminiRecord::Entries(Vec::new())
            }
        }
    }

    /// Convert one record.
    pub fn read(&mut self, record: &serde_json::Value) -> GeminiRecord {
        let is_first = self.records_read == 0;
        self.records_read += 1;
        let string = |key: &str| record.get(key).and_then(serde_json::Value::as_str);
        let object = |key: &str| record.get(key).filter(|value| value.is_object());
        if let Some(target) = string("$rewindTo") {
            self.rewind_to(target);
            return Self::carried(
                GeminiNoEventReason::Rewind,
                "Gemini CLI rewind: the resumed history ends before this message",
            );
        }
        if let Some(patch) = object("$patch") {
            return self.patch(patch);
        }
        if string("id").is_some() {
            return self.message(record);
        }
        if let Some(update) = object("$set") {
            if let Some(history) = update.get("messages").and_then(|m| m.as_array()) {
                // A full-history checkpoint replaces the history.
                let kept: HashSet<&str> = history
                    .iter()
                    .filter_map(|message| message.get("id").and_then(|id| id.as_str()))
                    .collect();
                self.forget(|id| !kept.contains(id));
            }
            return self.messages_of(update, GeminiNoEventReason::MetadataUpdate);
        }
        if is_first && string("sessionId").is_some() {
            return GeminiRecord::Entries(vec![Self::header(record)]);
        }
        if string("sessionId").is_some() && string("projectHash").is_some() {
            return self.messages_of(record, GeminiNoEventReason::MetadataUpdate);
        }
        GeminiRecord::Entries(vec![SessionEntryType::Unknown {
            description: "Unknown Gemini CLI session record".to_string(),
        }])
    }

    /// A record handed on as an `Unknown` marker ([`GeminiRecord::Carried`]).
    fn carried(reason: GeminiNoEventReason, description: &str) -> GeminiRecord {
        GeminiRecord::Carried(
            reason,
            SessionEntryType::Unknown {
                description: description.to_string(),
            },
        )
    }

    /// Drop the messages for which `drop` holds from the history.
    fn forget(&mut self, mut drop: impl FnMut(&str) -> bool) {
        let messages = &mut self.messages;
        self.order.retain(|id| {
            let dropped = drop(id);
            if dropped {
                messages.remove(id);
            }
            !dropped
        });
    }

    /// `$rewindTo`: drop `target` and every message after it, or the whole
    /// history when `target` is not in it, as Gemini CLI does.
    fn rewind_to(&mut self, target: &str) {
        let cut = self.order.iter().position(|id| id == target).unwrap_or(0);
        for id in self.order.drain(cut..) {
            self.messages.remove(&id);
        }
    }

    /// `$patch`: apply what changes the history (`removeIds`, `orderIds`),
    /// and convert a result a patch gives a converted call that had none.
    /// Content rewrites and replaced results do not convert: the originals
    /// already did, in full.
    fn patch(&mut self, patch: &serde_json::Value) -> GeminiRecord {
        let mut entries = Vec::new();
        let single = patch.get("id").and_then(|id| id.as_str()).map(|_| patch);
        let updates = patch.get("updates").and_then(|u| u.as_array()).into_iter().flatten();
        for update in single.into_iter().chain(updates) {
            let Some(converted) = update
                .get("id")
                .and_then(|id| id.as_str())
                .and_then(|id| self.messages.get_mut(id))
            else {
                continue;
            };
            let calls = update.get("toolCalls").and_then(|t| t.as_array()).into_iter().flatten();
            for call in calls {
                let Some(tool_id) = call.get("id").and_then(|id| id.as_str()) else {
                    continue;
                };
                let Some(result) = call.get("result").filter(|r| !r.is_null()) else {
                    continue;
                };
                if converted.tool_uses.contains(tool_id)
                    && converted.tool_results.insert(tool_id.to_string())
                {
                    entries.push(SessionEntryType::ToolResult {
                        tool_id: tool_id.to_string(),
                        content: tool_result_to_text(result),
                        // A patch carries no status.
                        is_error: false,
                    });
                }
            }
        }
        if let Some(removed) = patch.get("removeIds").and_then(|r| r.as_array()) {
            let removed: HashSet<&str> = removed.iter().filter_map(|id| id.as_str()).collect();
            self.forget(|id| removed.contains(id));
        }
        if let Some(ordered) = patch.get("orderIds").and_then(|o| o.as_array()) {
            // Gemini CLI keeps the messages it does not list first, then the
            // listed ones in the listed order.
            let ordered: Vec<&str> = ordered
                .iter()
                .filter_map(|id| id.as_str())
                .filter(|id| self.messages.contains_key(*id))
                .collect();
            let listed: HashSet<&str> = ordered.iter().copied().collect();
            let mut order: Vec<String> =
                self.order.iter().filter(|id| !listed.contains(id.as_str())).cloned().collect();
            let mut seen = HashSet::new();
            order.extend(ordered.into_iter().filter(|id| seen.insert(*id)).map(str::to_string));
            self.order = order;
        }
        let marker = SessionEntryType::Unknown {
            description: "Gemini CLI history rewrite of earlier messages".to_string(),
        };
        if entries.is_empty() {
            GeminiRecord::Carried(GeminiNoEventReason::HistoryRewrite, marker)
        } else {
            entries.push(marker);
            GeminiRecord::Entries(entries)
        }
    }

    /// The session header of a metadata record.
    fn header(record: &serde_json::Value) -> SessionEntryType {
        let session_id =
            record.get("sessionId").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let cwd = record
            .get("cwd")
            .or_else(|| record.get("projectRoot"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let mut metadata = record.clone();
        // A legacy document's messages are its records, not its metadata.
        if let Some(fields) = metadata.as_object_mut() {
            fields.remove("messages");
        }
        SessionEntryType::SessionHeader {
            session_id,
            cwd,
            metadata,
        }
    }

    /// The messages a metadata record carries in `messages` (a pre-0.4x
    /// full-history checkpoint), or `otherwise` when it adds none.
    fn messages_of(
        &mut self,
        record: &serde_json::Value,
        otherwise: GeminiNoEventReason,
    ) -> GeminiRecord {
        let mut entries = Vec::new();
        for message in record.get("messages").and_then(|m| m.as_array()).into_iter().flatten() {
            if message.get("id").and_then(serde_json::Value::as_str).is_some() {
                entries.extend(self.message(message).entries());
            }
        }
        if entries.is_empty() {
            GeminiRecord::NoEvent(otherwise)
        } else {
            GeminiRecord::Entries(entries)
        }
    }

    /// Convert a `MessageRecord`: a user or agent message, and a
    /// `(ToolUse, ToolResult)` pair per tool call, each only once per
    /// message of the history. A message appended again converts its text
    /// again only when the text changed.
    fn message(&mut self, value: &serde_json::Value) -> GeminiRecord {
        let id = value.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let msg_type = value.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        if !matches!(msg_type, "user" | "gemini") {
            // "info" / "warning" / "error", and any type a later Gemini CLI
            // adds: notices, as Gemini CLI's own resume filter treats them.
            return GeminiRecord::NoEvent(GeminiNoEventReason::Notice);
        }
        let seen_before = self.messages.contains_key(&id);
        if !seen_before {
            self.order.push(id.clone());
        }
        let converted = self.messages.entry(id).or_default();
        let mut entries = Vec::new();
        let text = value.get("content").map(part_list_to_text).unwrap_or_default();
        if !text.is_empty() && converted.text.as_deref() != Some(text.as_str()) {
            converted.text = Some(text.clone());
            entries.push(if msg_type == "user" {
                SessionEntryType::UserMessage { content: text }
            } else {
                SessionEntryType::AgentMessage {
                    content: text,
                    is_thinking: false,
                }
            });
        }
        let tool_calls = value.get("toolCalls").and_then(|t| t.as_array());
        for call in tool_calls.into_iter().flatten() {
            let tool_id = call.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            if converted.tool_uses.insert(tool_id.clone()) {
                entries.push(SessionEntryType::ToolUse {
                    tool_name: call
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    tool_id: Some(tool_id.clone()),
                    args: call.get("args").cloned().unwrap_or_else(|| serde_json::json!({})),
                });
            }
            if let Some(result) = call.get("result").filter(|r| !r.is_null()) {
                if converted.tool_results.insert(tool_id.clone()) {
                    let status = call.get("status").and_then(|s| s.as_str()).unwrap_or_default();
                    entries.push(SessionEntryType::ToolResult {
                        tool_id,
                        content: tool_result_to_text(result),
                        is_error: status.eq_ignore_ascii_case("error")
                            || status.eq_ignore_ascii_case("failed"),
                    });
                }
            }
        }
        if !entries.is_empty() {
            GeminiRecord::Entries(entries)
        } else if seen_before {
            GeminiRecord::NoEvent(GeminiNoEventReason::MessageUpdate)
        } else {
            GeminiRecord::NoEvent(GeminiNoEventReason::EmptyMessage)
        }
    }
}

/// The records of a pre-0.4x Gemini CLI session file, `session-<ts>-<id>.json`:
/// one `ConversationRecord` document (`sessionId`, `projectHash`,
/// `startTime`, `lastUpdated`, `messages[]`, …) that Gemini CLI rewrote
/// whole on every change. They are rendered as the lines the JSONL format
/// that replaced it holds: the metadata without `messages` first, then each
/// message, as compact JSON. A reader converts them as it converts those
/// lines ([`GeminiRecordReader`]), and the import audit accounts for them as
/// lines. `None` when the document is not a JSON object.
pub fn legacy_session_document_records(document: &serde_json::Value) -> Option<Vec<String>> {
    let fields = document.as_object()?;
    let mut header = fields.clone();
    let messages = header.remove("messages");
    let mut records = vec![serde_json::Value::Object(header).to_string()];
    for message in messages.as_ref().and_then(|m| m.as_array()).into_iter().flatten() {
        records.push(message.to_string());
    }
    Some(records)
}

/// Whether `path` is a pre-0.4x Gemini CLI session document
/// (`session-*.json`) rather than a JSONL session file.
pub fn is_legacy_session_document(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "json")
}

/// Whether `path` is a pre-0.4x session document that a later Gemini CLI
/// migrated: resuming it, Gemini CLI copies the whole document into
/// `<same name>.jsonl` beside it and from then on appends there, leaving the
/// document in place (`ChatRecordingService.initialize`,
/// `packages/core/src/services/chatRecordingService.ts`). The JSONL file
/// holds the same conversation and its continuation, so a reader of the
/// whole store reads that one and counts the document as a copy.
pub fn is_migrated_legacy_session_document(path: &Path) -> bool {
    is_legacy_session_document(path) && path.with_extension("jsonl").is_file()
}

/// Gemini CLI session file watcher.
///
/// Monitors a Gemini CLI `session-*.jsonl` file and emits [`SessionFileEvent`]s
/// as new entries are written. Like the other watchers this uses polling-based
/// file monitoring and an [`IncrementalJsonlParser`] to track the file offset.
#[derive(Debug)]
pub struct GeminiSessionWatcher {
    /// Path to the session file being watched.
    session_path: PathBuf,
    /// Whether the watcher is currently running.
    running: Arc<AtomicBool>,
    /// Current byte offset in the file.
    offset: Arc<AtomicU64>,
    /// Whether the source is read once as a complete file
    /// ([`SessionFileWatcher::prepare_complete_read`]): a legacy document
    /// that does not parse then ends the read instead of being read again.
    complete_read: bool,
    /// How the watch loop waits at the end of the file for more
    /// ([`SessionFileWatcher::set_tail_wake`]).
    tail_wake: TailWake,
    /// Entries that failed to parse; see [`EntryParseFailures`]. A line that
    /// is not JSON converts to nothing and is counted by the import's own
    /// scan, so this counts only the lines the framing skipped for being
    /// longer than [`JsonlFramingLimits::max_line_bytes`]: the scan reads
    /// such a line as valid JSON, and would not report it.
    parse_failures: Arc<EntryParseFailures>,
    /// Shutdown signal sender.
    shutdown_tx: Option<mpsc::Sender<()>>,
}

/// How a watch loop reads: where it starts, whether the source is complete,
/// how it waits for more, and where it counts the lines it skips.
struct LoopMode {
    start_from_end: bool,
    complete_read: bool,
    tail_wake: TailWake,
    parse_failures: Arc<EntryParseFailures>,
}

impl GeminiSessionWatcher {
    /// Create a new Gemini session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the `session-*.jsonl` file to watch.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            complete_read: false,
            tail_wake: TailWake::polling(),
            parse_failures: EntryParseFailures::new(),
            shutdown_tx: None,
        }
    }

    /// Expand one JSONL line into zero or more [`SessionEntryType`]s, as the
    /// first record a [`GeminiRecordReader`] sees (`is_first_line`) or as a
    /// later one with nothing before it (the unit tests' entry point). A
    /// reader of a whole file keeps one [`GeminiRecordReader`] across its
    /// lines instead, so that a message Gemini CLI appends again is not
    /// converted twice.
    #[cfg(test)]
    pub(crate) fn parse_line(json_line: &str, is_first_line: bool) -> Vec<SessionEntryType> {
        let mut reader = GeminiRecordReader::default();
        if !is_first_line {
            reader.records_read = 1;
        }
        reader.read_line(json_line).entries()
    }

    /// Why `record`, read in order after the records `reader` has read,
    /// converts to no conversation event (none at all, or only the `Unknown`
    /// marker of [`GeminiRecord::Carried`]), or `None` when it converts. The
    /// import audit keeps one reader per file for this
    /// (`ah session-file audit`; FSA2m class M11).
    pub fn no_event_reason(
        reader: &mut GeminiRecordReader,
        record: &serde_json::Value,
    ) -> Option<GeminiNoEventReason> {
        reader.read(record).no_event_reason()
    }

    /// Teach `reader` the records of the first `end` bytes of
    /// `session_path` without forwarding them, as a watch that starts at
    /// `end` must. The prefix is framed as the tail is (capped lines), and
    /// only its last [`JsonlFramingLimits::max_session_read_bytes`] are read
    /// ([`prefix_seed_start`]): a message appended again after more than that
    /// was written since converts again, which is better than a watch that
    /// cannot start. A read error leaves the reader with what it learned
    /// before it, with a warning.
    async fn seed_reader_from_prefix(
        session_path: &Path,
        end: u64,
        reader: &mut GeminiRecordReader,
    ) {
        let limits = JsonlFramingLimits::SESSION_WATCHERS;
        let start = prefix_seed_start(end, &limits);
        let seeded = async {
            let mut file = open_session_file_async(session_path).await?;
            file.seek(SeekFrom::Start(start)).await?;
            let mut seed = IncrementalJsonlParser::with_limits(start, limits);
            if start > 0 {
                seed.resync_at_next_line();
            }
            seed.read_records_from(&mut file, end - start, |_, line| {
                let _ = reader.read_line(&line);
            })
            .await
        }
        .await;
        if let Err(error) = seeded {
            warn!(
                "GeminiSessionWatcher: Error reading the records before offset {} of {}: {}",
                end,
                session_path.display(),
                error
            );
        }
    }

    /// Watch the file and emit events on the channel.
    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        mode: LoopMode,
    ) {
        if is_legacy_session_document(&session_path) {
            Self::watch_document_loop(session_path, running, offset, event_tx, shutdown_rx, mode)
                .await;
            return;
        }
        let LoopMode {
            start_from_end,
            tail_wake,
            parse_failures,
            ..
        } = mode;
        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(parse_failures, "GeminiSessionWatcher");
        let mut buffer = vec![0u8; 8192];
        let mut reader = GeminiRecordReader::default();
        let mut event_index: u64 = 0;

        // Wait for the file to exist.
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
                        "GeminiSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tail_wake.wait().await;
                }
                Err(e) => {
                    warn!(
                        "GeminiSessionWatcher: Error opening file: {} - {}",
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
                // The records already written are not forwarded, but the
                // reader must know their messages, or the next append of one
                // would convert again.
                Self::seed_reader_from_prefix(&session_path, pos, &mut reader).await;
                debug!("GeminiSessionWatcher: Starting from end at offset {}", pos);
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
                warn!("GeminiSessionWatcher: Error seeking: {}", e);
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    tail_wake.wait().await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        for entry_type in reader.read_line(&json_line).entries() {
                            let mut event = SessionFileEvent::new(
                                format!("gemini-{}", Uuid::new_v4()),
                                entry_type,
                                line_offset,
                                AgentType::Gemini,
                            );
                            event.raw_json = Some(json_line.clone());
                            event.file_offset = event_index;
                            event_index += 1;
                            if event_tx.send(event).await.is_err() {
                                running.store(false, Ordering::Relaxed);
                                return;
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("GeminiSessionWatcher: Error reading file: {}", e);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("GeminiSessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);
                            reader = GeminiRecordReader::default();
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

impl GeminiSessionWatcher {
    /// Watch a pre-0.4x `session-*.json` document
    /// ([`legacy_session_document_records`]). Gemini CLI rewrote it whole on
    /// every change, so each change is read whole, and the one
    /// [`GeminiRecordReader`] across reads forwards only what is new: the
    /// header once, each message's text, calls and results once.
    ///
    /// The offset is the length of the document last read: a one-shot read
    /// has read to the end once it equals the file's length. A document that
    /// does not parse is read again on the next poll while it may be
    /// mid-rewrite; a complete file that does not parse ends the read, which
    /// then fails rather than waiting for a change that will not come.
    async fn watch_document_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        mode: LoopMode,
    ) {
        let LoopMode {
            start_from_end,
            complete_read,
            tail_wake,
            parse_failures,
        } = mode;
        let mut reader = GeminiRecordReader::default();
        let mut event_index: u64 = 0;
        let mut forward = !start_from_end;
        let mut last_read: Option<Vec<u8>> = None;
        // A document is one record: it is read whole only when it is no
        // larger than one may be, and its size is checked before it is read.
        let limit = JsonlFramingLimits::SESSION_WATCHERS.max_line_bytes as u64;
        let mut too_large_warned: Option<u64> = None;
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            let read = match tokio::fs::metadata(&session_path).await {
                Ok(metadata) if metadata.len() > limit => Ok(None),
                Ok(_) => read_bounded(&session_path, limit).await,
                Err(error) => Err(error),
            };
            let bytes = match read {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    let size = tokio::fs::metadata(&session_path)
                        .await
                        .map_or(limit.saturating_add(1), |metadata| metadata.len());
                    if too_large_warned != Some(size) {
                        let error = format!(
                            "{} holds {} bytes, more than a session document may ({} bytes); \
                             it is not read",
                            session_path.display(),
                            size,
                            limit
                        );
                        if too_large_warned.is_none() {
                            // The document is one record, rejected whole:
                            // counted once however it grows, as a JSONL line
                            // skipped for its length is.
                            parse_failures.record("GeminiSessionWatcher", Some(0), &error);
                        } else {
                            warn!("GeminiSessionWatcher: {error}");
                        }
                        too_large_warned = Some(size);
                    }
                    if complete_read {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    tail_wake.wait().await;
                    continue;
                }
                Err(error) => {
                    trace!("GeminiSessionWatcher: cannot read document yet: {error}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                }
            };
            if last_read.as_ref() == Some(&bytes) {
                tail_wake.wait().await;
                continue;
            }
            // A document too costly to parse (SEC-681) is treated as one
            // that does not parse.
            let records = crate::session_watchers::parse_json_checked::<serde_json::Value>(&bytes)
                .and_then(|document| legacy_session_document_records(&document));
            let Some(records) = records else {
                if complete_read {
                    warn!(
                        "GeminiSessionWatcher: {} is not a session document",
                        session_path.display()
                    );
                    running.store(false, Ordering::Relaxed);
                    return;
                }
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            };
            // On a rewrite the header is no longer the first record the
            // reader sees, so it converts to no event (`MetadataUpdate`).
            for (position, record) in records.iter().enumerate() {
                for entry_type in reader.read_line(record).entries() {
                    if !forward {
                        continue;
                    }
                    let mut event = SessionFileEvent::new(
                        format!("gemini-{}", Uuid::new_v4()),
                        entry_type,
                        position as u64,
                        AgentType::Gemini,
                    );
                    event.raw_json = Some(record.clone());
                    event.file_offset = event_index;
                    event_index += 1;
                    if event_tx.send(event).await.is_err() {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                }
            }
            forward = true;
            offset.store(bytes.len() as u64, Ordering::Relaxed);
            last_read = Some(bytes);
            tail_wake.wait().await;
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for GeminiSessionWatcher {
    fn drop(&mut self) {
        if self.shutdown_tx.is_some() {
            self.tail_wake.interrupt();
        }
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for GeminiSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Gemini
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        if self.running.load(Ordering::Relaxed) {
            return Err(super::SessionWatcherError::Io(std::io::Error::new(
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
        let mode = LoopMode {
            start_from_end,
            complete_read: self.complete_read,
            tail_wake: self.tail_wake.clone(),
            parse_failures: Arc::clone(&self.parse_failures),
        };

        tokio::spawn(async move {
            Self::watch_loop(session_path, running, offset, event_tx, shutdown_rx, mode).await;
        });

        debug!(
            "GeminiSessionWatcher: Started watching {}",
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
        self.tail_wake.interrupt();
        debug!(
            "GeminiSessionWatcher: Stopped watching {}",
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

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }

    fn set_tail_wake(&mut self, wake: TailWake) {
        self.tail_wake = wake;
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::time::{Duration, timeout};

    fn metadata_line(session_id: &str) -> String {
        format!(
            r#"{{"sessionId":"{session_id}","projectHash":"deadbeef","startTime":"2026-07-18T10:00:00.000Z","lastUpdated":"2026-07-18T10:01:00.000Z","kind":"main"}}"#
        )
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_metadata_header() {
        let entries = GeminiSessionWatcher::parse_line(&metadata_line("sess-1"), true);
        assert_eq!(entries.len(), 1);
        match &entries[0] {
            SessionEntryType::SessionHeader { session_id, .. } => {
                assert_eq!(session_id, "sess-1");
            }
            other => panic!("expected SessionHeader, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_user_message_string_content() {
        let line = r#"{"id":"m1","type":"user","content":"Hello Gemini","timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "Hello Gemini")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_user_message_part_array_content() {
        let line = r#"{"id":"m1","type":"user","content":[{"text":"Hello "},{"text":"world"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "Hello world")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_gemini_message_with_tool_call() {
        let line = r#"{"id":"m2","type":"gemini","content":"Running command","toolCalls":[{"id":"call_1","name":"run_shell_command","args":{"command":"ls -la"},"result":"file1.txt\nfile2.txt","status":"success","timestamp":"t"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        // agent message + tool use + tool result
        assert_eq!(entries.len(), 3, "entries: {entries:#?}");
        assert!(
            matches!(&entries[0], SessionEntryType::AgentMessage { content, .. } if content == "Running command")
        );
        assert!(matches!(
            &entries[1],
            SessionEntryType::ToolUse { tool_name, tool_id, args }
                if tool_name == "run_shell_command"
                    && tool_id.as_deref() == Some("call_1")
                    && args["command"] == "ls -la"
        ));
        assert!(matches!(
            &entries[2],
            SessionEntryType::ToolResult { tool_id, content, is_error }
                if tool_id == "call_1" && content.contains("file1.txt") && !*is_error
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_gemini_tool_call_error_status() {
        let line = r#"{"id":"m2","type":"gemini","content":"","toolCalls":[{"id":"c1","name":"run_shell_command","args":{},"result":"boom","status":"error","timestamp":"t"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        // no text -> just tool use + tool result
        assert_eq!(entries.len(), 2);
        assert!(matches!(&entries[0], SessionEntryType::ToolUse { .. }));
        assert!(matches!(&entries[1], SessionEntryType::ToolResult { is_error, .. } if *is_error));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_gemini_structured_result() {
        let line = r#"{"id":"m2","type":"gemini","content":"x","toolCalls":[{"id":"c1","name":"read_file","args":{},"result":{"response":{"output":"fn main() {}"}},"status":"success","timestamp":"t"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        assert!(matches!(
            entries.last().unwrap(),
            SessionEntryType::ToolResult { content, .. } if content == "fn main() {}"
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_info_records_are_skipped() {
        let line = r#"{"id":"i1","type":"info","content":"Imported session","timestamp":"t"}"#;
        assert!(GeminiSessionWatcher::parse_line(line, false).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/session-1.jsonl");
        let watcher = GeminiSessionWatcher::new(path.clone());
        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Gemini);
        assert!(!watcher.is_running());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_reads_full_session() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("session-123.jsonl");
        let lines = [
            metadata_line("sess-abc"),
            r#"{"id":"m1","type":"user","content":"Create a utils module","timestamp":"t"}"#.to_string(),
            r#"{"id":"m2","type":"gemini","content":"On it.","toolCalls":[{"id":"c1","name":"run_shell_command","args":{"command":"cat project.toml"},"result":"ok","status":"success","timestamp":"t"}],"timestamp":"t"}"#.to_string(),
        ];
        fs::write(&path, lines.join("\n") + "\n").await.unwrap();

        let mut watcher = GeminiSessionWatcher::new(path.clone());
        let mut rx = watcher.start(false).await.unwrap();

        let mut got = Vec::new();
        // header + user + agent + tooluse + toolresult = 5
        for _ in 0..5 {
            match timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ev)) => got.push(ev.entry_type),
                _ => break,
            }
        }
        watcher.stop().await.unwrap();

        assert_eq!(got.len(), 5, "got: {got:#?}");
        assert!(matches!(&got[0], SessionEntryType::SessionHeader { .. }));
        assert!(matches!(&got[1], SessionEntryType::UserMessage { .. }));
        assert!(matches!(&got[2], SessionEntryType::AgentMessage { .. }));
        assert!(matches!(&got[3], SessionEntryType::ToolUse { .. }));
        assert!(matches!(&got[4], SessionEntryType::ToolResult { .. }));
    }

    /// The test's own log file, under `target/test-logs`.
    fn test_log(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/gemini-session-watcher");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        dir.join(format!("{name}-{}.log", Uuid::new_v4()))
    }

    /// FSA2m class M11: Gemini CLI 0.6x appends a message again under its
    /// `id` when it adds token counts or tool calls, and interleaves `$set`
    /// metadata updates, `$patch` history rewrites and `$rewindTo` rewinds.
    /// The read converts each message's text, calls and results once and
    /// nothing for the bookkeeping. The shapes are synthetic, from
    /// `chatRecordingTypes.ts` / `chatRecordingService.ts` (0.64.0).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn appended_again_messages_and_bookkeeping_convert_once() {
        let log = test_log("appended_again_messages_and_bookkeeping_convert_once");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("session-2026-05-13T18-59-0b0e2f8e.jsonl");
        let call = r#"{"id":"c1","name":"run_shell_command","args":{"command":"ls"},"result":[{"text":"a.txt"}],"status":"success","timestamp":"t"}"#;
        let lines = [
            metadata_line("sess-0x"),
            r#"{"id":"m1","type":"user","content":[{"text":"list"}],"timestamp":"t"}"#.to_string(),
            r#"{"$set":{"lastUpdated":"2026-05-13T19:00:00.000Z"}}"#.to_string(),
            r#"{"id":"m2","type":"gemini","content":"On it.","thoughts":[],"timestamp":"t"}"#
                .to_string(),
            format!(
                r#"{{"id":"m2","type":"gemini","content":"On it.","toolCalls":[{call}],"timestamp":"t"}}"#
            ),
            format!(
                r#"{{"id":"m2","type":"gemini","content":"On it.","toolCalls":[{call}],"tokens":{{"input":1,"output":1,"cached":0,"total":2}},"timestamp":"t"}}"#
            ),
            r#"{"id":"n1","type":"info","content":"Request cancelled.","timestamp":"t"}"#
                .to_string(),
            r#"{"$patch":{"updates":[{"id":"m2","content":"masked"}]}}"#.to_string(),
            r#"{"$rewindTo":"m2"}"#.to_string(),
        ];
        fs::write(&path, lines.join("\n") + "\n").await.unwrap();
        let mut watcher = GeminiSessionWatcher::new(path);
        let events = crate::session_watchers::read_complete_session_file(&mut watcher)
            .await
            .expect("read");
        let entries: Vec<_> = events.into_iter().map(|event| event.entry_type).collect();
        std::fs::write(&log, format!("{entries:#?}\n")).expect("write log");
        let hint = format!("log={}", log.display());
        assert_eq!(
            entries.len(),
            7,
            "header, prompt, answer, call, result, the patch and rewind markers; {hint}"
        );
        assert!(
            matches!(&entries[0], SessionEntryType::SessionHeader { .. }),
            "{hint}"
        );
        assert!(
            matches!(&entries[1], SessionEntryType::UserMessage { content } if content == "list"),
            "{hint}"
        );
        assert!(
            matches!(&entries[2], SessionEntryType::AgentMessage { content, .. } if content == "On it."),
            "{hint}"
        );
        assert!(
            matches!(&entries[3], SessionEntryType::ToolUse { tool_id, .. } if tool_id.as_deref() == Some("c1")),
            "{hint}"
        );
        assert!(
            matches!(&entries[4], SessionEntryType::ToolResult { tool_id, content, .. } if tool_id == "c1" && content == "a.txt"),
            "{hint}"
        );
        assert!(
            matches!(&entries[5], SessionEntryType::Unknown { .. })
                && matches!(&entries[6], SessionEntryType::Unknown { .. }),
            "the patch and the rewind are carried as markers; {hint}"
        );

        let mut reader = GeminiRecordReader::default();
        let reasons: Vec<_> = lines
            .iter()
            .map(|line| {
                GeminiSessionWatcher::no_event_reason(
                    &mut reader,
                    &serde_json::from_str(line).expect("json"),
                )
                .map(GeminiNoEventReason::as_str)
            })
            .collect();
        assert_eq!(
            reasons,
            [
                None,
                None,
                Some("metadata-update"),
                None,
                None,
                Some("message-update"),
                Some("notice"),
                Some("history-rewrite"),
                Some("rewind"),
            ],
            "{hint}"
        );
    }

    /// FSA2m class M11: a pre-0.4x session, one `session-*.json` document
    /// (`ConversationRecord`, pretty-printed), reads as its JSONL successor
    /// does.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn legacy_session_document_reads_as_a_session() {
        let log = test_log("legacy_session_document_reads_as_a_session");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("session-2025-11-26T13-00-0b0e2f8e.json");
        let document = serde_json::json!({
            "sessionId": "sess-legacy", "projectHash": "deadbeef",
            "startTime": "2025-11-26T13:00:00.000Z", "lastUpdated": "2025-11-26T13:00:09.000Z",
            "messages": [
                {"id": "u1", "type": "user", "content": "hello", "timestamp": "t"},
                {"id": "g1", "type": "gemini", "content": "hi", "timestamp": "t",
                 "toolCalls": [{"id": "c1", "name": "read_file", "args": {}, "result": "x",
                                "status": "success", "timestamp": "t"}]}
            ]
        });
        fs::write(&path, serde_json::to_string_pretty(&document).unwrap())
            .await
            .unwrap();
        let mut watcher = GeminiSessionWatcher::new(path);
        let events = crate::session_watchers::read_complete_session_file(&mut watcher)
            .await
            .expect("read");
        let entries: Vec<_> = events.into_iter().map(|event| event.entry_type).collect();
        std::fs::write(&log, format!("{entries:#?}\n")).expect("write log");
        let hint = format!("log={}", log.display());
        assert_eq!(entries.len(), 5, "{hint}");
        assert!(
            matches!(&entries[0], SessionEntryType::SessionHeader { session_id, metadata, .. }
                if session_id == "sess-legacy" && metadata.get("messages").is_none()),
            "{hint}"
        );
        assert!(
            matches!(&entries[1], SessionEntryType::UserMessage { content } if content == "hello"),
            "{hint}"
        );
        assert!(
            matches!(&entries[2], SessionEntryType::AgentMessage { content, .. } if content == "hi"),
            "{hint}"
        );
        assert!(
            matches!(&entries[3], SessionEntryType::ToolUse { .. }),
            "{hint}"
        );
        assert!(
            matches!(&entries[4], SessionEntryType::ToolResult { .. }),
            "{hint}"
        );

        // A complete document that is no session ends the read with an error.
        let broken = temp.path().join("session-2025-11-26T13-01-0b0e2f8e.json");
        fs::write(&broken, "{ not json").await.unwrap();
        let mut watcher = GeminiSessionWatcher::new(broken);
        let read = timeout(
            Duration::from_secs(30),
            crate::session_watchers::read_complete_session_file(&mut watcher),
        )
        .await
        .expect("the read ends");
        assert!(read.is_err(), "{hint}");
    }

    /// FSA2m class M11: what a rewind and a history rewrite change. Gemini
    /// CLI drops the rewound or removed messages from the history it
    /// resumes, so a message it later appends under such an id converts in
    /// full; a patch that gives a converted call its first result converts
    /// that result; a message appended again with a changed text converts
    /// the new text. Nothing the log holds is left unconverted. Synthetic,
    /// from `loadConversationRecord` (0.64.0).
    #[test]
    #[serial_test::parallel(env)]
    fn rewinds_and_rewrites_drop_messages_from_the_resumed_history() {
        let log = test_log("rewinds_and_rewrites_drop_messages_from_the_resumed_history");
        let lines = [
            metadata_line("sess-0y"),
            r#"{"id":"m1","type":"user","content":"first","timestamp":"t"}"#.to_string(),
            r#"{"id":"m2","type":"gemini","content":"answer","timestamp":"t","toolCalls":[{"id":"c1","name":"read_file","args":{},"status":"executing","timestamp":"t"}]}"#.to_string(),
            r#"{"$patch":{"id":"m2","toolCalls":[{"id":"c1","result":[{"text":"late result"}]}]}}"#.to_string(),
            r#"{"id":"m2","type":"gemini","content":"answer, revised","timestamp":"t"}"#.to_string(),
            r#"{"$rewindTo":"m2"}"#.to_string(),
            r#"{"id":"m2","type":"gemini","content":"answer, revised","timestamp":"t"}"#.to_string(),
            r#"{"$patch":{"removeIds":["m1"],"orderIds":["m2"]}}"#.to_string(),
            r#"{"id":"m1","type":"user","content":"first","timestamp":"t"}"#.to_string(),
            r#"{"$rewindTo":"absent"}"#.to_string(),
            r#"{"id":"m2","type":"gemini","content":"answer, revised","timestamp":"t"}"#.to_string(),
        ];
        let mut reader = GeminiRecordReader::default();
        let read: Vec<_> = lines.iter().map(|line| reader.read_line(line)).collect();
        std::fs::write(&log, format!("{read:#?}\n")).expect("write log");
        let hint = format!("log={}", log.display());
        let reasons: Vec<_> = read.iter().map(GeminiRecord::no_event_reason).collect();
        assert_eq!(
            reasons,
            [
                None,
                None,
                None,
                None,
                None,
                Some(GeminiNoEventReason::Rewind),
                None,
                Some(GeminiNoEventReason::HistoryRewrite),
                None,
                Some(GeminiNoEventReason::Rewind),
                None,
            ],
            "{hint}"
        );
        let entries: Vec<Vec<SessionEntryType>> =
            read.into_iter().map(GeminiRecord::entries).collect();
        assert!(
            matches!(entries[3].as_slice(), [SessionEntryType::ToolResult { tool_id, content, .. }, SessionEntryType::Unknown { .. }]
                if tool_id == "c1" && content == "late result"),
            "a patch's first result for a call converts; {hint}"
        );
        assert!(
            matches!(entries[4].as_slice(), [SessionEntryType::AgentMessage { content, .. }] if content == "answer, revised"),
            "a changed text appended again converts; {hint}"
        );
        assert!(
            matches!(entries[6].as_slice(), [SessionEntryType::AgentMessage { content, .. }] if content == "answer, revised"),
            "a message appended after a rewind removed it converts in full; {hint}"
        );
        assert!(
            matches!(entries[8].as_slice(), [SessionEntryType::UserMessage { content }] if content == "first"),
            "a message appended after a patch removed it converts; {hint}"
        );
        assert!(
            matches!(entries[10].as_slice(), [SessionEntryType::AgentMessage { content, .. }] if content == "answer, revised"),
            "a rewind to an unknown id clears the whole history, as in Gemini CLI; {hint}"
        );
    }
}
