// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub Copilot CLI session event watcher.
//!
//! Copilot CLI 1.0.40 persists its authoritative semantic conversation stream
//! under `<COPILOT_HOME or ~/.copilot>/session-state/<session UUID>/events.jsonl`.
//! The installed package's `schemas/session-events.schema.json` describes the
//! records, while its session-store implementation serializes batches as
//! newline-terminated JSON and appends them with `fs/promises.appendFile`.
//! Session rewind rewrites a retained prefix with `writeFile`. See the official
//! [v1.0.40 release](https://github.com/github/copilot-cli/releases/tag/v1.0.40).
//!
//! Consequently this watcher buffers incomplete trailing records, verifies its
//! consumed prefix across rewrites/replacements, and deduplicates rescanned
//! records by Copilot's persisted event UUID. `workspace.yaml`, checkpoints,
//! and `session.db` are deliberately not watched: they contain metadata,
//! summaries, and task state, not the canonical conversation.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use ah_core::observed_events::AgentType;
use ah_core::scan_budget::{ScanBudget, TRUNCATION_MARKER};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};

use super::open_session_file_async;
use super::recorder_ingest::{NativeSessionFileIdentity, native_session_file_identity};
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    JsonlFramingLimits, SessionEntryType, SessionFileEvent, SessionFileWatcher,
    SessionWatcherError, SessionWatcherResult, TailWake, prefix_seed_start,
};

/// How many bytes before its offset the watch keeps, to verify that a log
/// whose metadata changed still holds what was read (an append), rather than
/// a rewind or a replacement.
const CONSUMED_TAIL_VERIFY_BYTES: usize = 256;

/// Return the session ID encoded by a Copilot 1.0.40 session-event path.
///
/// The current layout is `session-state/<uuid>/events.jsonl`; the package also
/// reads and migrates the older `session-state/<uuid>.jsonl` layout. Normalize
/// separators explicitly so callers can classify captured Windows paths while
/// running on a Unix host.
pub(crate) fn copilot_session_id_from_path(path: &Path) -> Option<String> {
    let normalized = path.to_string_lossy().replace('\\', "/");
    let mut components = normalized.rsplit('/');
    let file_name = components.next()?;
    let parent = components.next()?;

    let candidate = if file_name == "events.jsonl" && components.next() == Some("session-state") {
        parent
    } else if parent == "session-state" {
        file_name.strip_suffix(".jsonl")?
    } else {
        return None;
    };

    let session_id = uuid::Uuid::parse_str(candidate).ok()?;
    (session_id.get_version() == Some(uuid::Version::Random)).then(|| candidate.to_owned())
}

/// The record cap of the Copilot session watcher (audit-mgr #681; the rule and
/// every scanner's caps are in [`ah_core::scan_budget`]).
///
/// A record is one line of `events.jsonl`, and a tool's whole output lands in
/// one, so what a command printed reaches this watcher. The watcher holds at
/// most 16 MiB of one record, half the 32 MiB per line of
/// [`JsonlFramingLimits::SESSION_WATCHERS`] (SEC-680/SEC-681), which the
/// other session watchers frame with. A longer record is left out whole,
/// since a cut JSON value does not parse, and counted in
/// [`EntryParseFailures`] at its offset, with a message that starts with
/// [`TRUNCATION_MARKER`]. A watcher started at the end of the log reads at
/// most the last [`JsonlFramingLimits::max_session_read_bytes`] of the history
/// it skips, through the same cap, a slice at a time, instead of reading the
/// file whole.
pub const COPILOT_RECORD_BUDGET: ScanBudget = ScanBudget::new(16 << 20, 1, 16 << 20);

/// The most bytes [`CappedJsonlFraming::feed`] gives its parser at once, and
/// the size of the reads that scan the skipped history: a partial record held
/// exceeds the cap by at most this.
const FEED_SLICE_BYTES: usize = 64 * 1024;

/// The bounds the Copilot session watcher frames and reads with: the session
/// watchers' shared limits (SEC-680/SEC-681), with the stricter record cap of
/// [`COPILOT_RECORD_BUDGET`] per line and reads of [`FEED_SLICE_BYTES`]. The
/// per-session read (the history a watch started at the end learns) and the
/// parse budget are the shared ones.
const COPILOT_FRAMING_LIMITS: JsonlFramingLimits = JsonlFramingLimits {
    max_line_bytes: COPILOT_RECORD_BUDGET.max_item_bytes,
    max_read_bytes: FEED_SLICE_BYTES,
    ..JsonlFramingLimits::SESSION_WATCHERS
};

/// A record that [`CappedJsonlFraming`] left out: where it starts in the log
/// and how many bytes it held before its newline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OversizedRecord {
    /// The offset of the record's first byte.
    pub offset: u64,
    /// The record's length, its newline excluded.
    pub bytes: u64,
}

impl std::fmt::Display for OversizedRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{TRUNCATION_MARKER} a record of {} bytes left out: longer than the record cap",
            self.bytes
        )
    }
}

/// Frames `events.jsonl` records with the session watchers' shared
/// [`IncrementalJsonlParser`] while holding at most `max_record_bytes` of one
/// record (#681).
///
/// A record that grows past the cap is dropped as it arrives, up to its
/// newline, and reported once, by [`Self::feed`], as an [`OversizedRecord`].
/// Records within the cap come out as the parser yields them. The parser
/// beneath keeps its other bounds ([`COPILOT_FRAMING_LIMITS`]): a record whose
/// parse it estimates above the parse budget is skipped, and counted where
/// [`Self::counting_failures_in`] says. Its per-line maximum is set above the
/// cap plus one slice, so that only this framing drops a record for its
/// length, and a record is counted once.
#[derive(Debug)]
pub struct CappedJsonlFraming {
    parser: IncrementalJsonlParser,
    max_record_bytes: usize,
    /// The record being dropped, until its newline arrives.
    skipping: Option<OversizedRecord>,
    /// Where the rest of a line a read started inside begins, while it is
    /// passed over ([`Self::resync_at_next_line`]): it is no record, and is
    /// neither yielded nor reported.
    resyncing_from: Option<u64>,
    /// Where the parser counts the records it skips, and the watcher's name.
    failures: Option<(Arc<EntryParseFailures>, &'static str)>,
}

impl CappedJsonlFraming {
    /// Frame from `start_offset`, holding at most `max_record_bytes` (at least
    /// one) of a record.
    pub fn new(start_offset: u64, max_record_bytes: usize) -> Self {
        let max_record_bytes = max_record_bytes.max(1);
        Self {
            parser: Self::capped_parser(start_offset, max_record_bytes, None),
            max_record_bytes,
            skipping: None,
            resyncing_from: None,
            failures: None,
        }
    }

    /// Count each record the parser beneath skips (a parse estimated above
    /// [`JsonlFramingLimits::max_parse_bytes`]) as a failed entry of `watcher`
    /// in `failures`, as
    /// [`IncrementalJsonlParser::counting_skipped_lines_in`] does. A record
    /// over the cap is reported by [`Self::feed`] instead.
    #[must_use]
    pub fn counting_failures_in(
        mut self,
        failures: Arc<EntryParseFailures>,
        watcher: &'static str,
    ) -> Self {
        self.failures = Some((failures, watcher));
        self.parser = self.new_parser(self.parser.offset());
        self
    }

    /// A parser at `offset` with this framing's limits and failure counter.
    fn new_parser(&self, offset: u64) -> IncrementalJsonlParser {
        Self::capped_parser(offset, self.max_record_bytes, self.failures.as_ref())
    }

    /// A parser at `offset` for a framing that holds at most
    /// `max_record_bytes` of a record, counting what it skips in `failures`.
    fn capped_parser(
        offset: u64,
        max_record_bytes: usize,
        failures: Option<&(Arc<EntryParseFailures>, &'static str)>,
    ) -> IncrementalJsonlParser {
        let limits = JsonlFramingLimits {
            // Above what the framing ever lets the parser hold (the cap and
            // one slice), so that the cap, not the parser, drops a record.
            max_line_bytes: max_record_bytes.saturating_add(FEED_SLICE_BYTES),
            ..COPILOT_FRAMING_LIMITS
        };
        let parser = IncrementalJsonlParser::with_limits(offset, limits);
        match failures {
            Some((failures, watcher)) => {
                parser.counting_skipped_lines_in(Arc::clone(failures), watcher)
            }
            None => parser,
        }
    }

    /// The offset just past the bytes fed so far.
    pub fn offset(&self) -> u64 {
        self.parser.offset()
    }

    /// Whether a record has begun and not yet ended, held, being dropped or
    /// being passed over.
    pub fn has_partial_line(&self) -> bool {
        self.resyncing_from.is_some() || self.skipping.is_some() || self.parser.has_partial_line()
    }

    /// The offset just past the last complete record.
    pub fn complete_offset(&self) -> u64 {
        if let Some(from) = self.resyncing_from {
            return from;
        }
        self.skipping
            .map_or_else(|| self.parser.complete_offset(), |record| record.offset)
    }

    /// The bytes of a partial record held now: at most the cap once
    /// [`Self::feed`] returns, and the cap plus one 64 KiB slice while it runs.
    pub fn held_bytes(&self) -> u64 {
        self.parser.offset() - self.parser.complete_offset()
    }

    /// Clear the state and continue from `new_offset`.
    pub fn reset(&mut self, new_offset: u64) {
        self.parser.reset(new_offset);
        self.skipping = None;
        self.resyncing_from = None;
    }

    /// Frame nothing until the next newline: the next byte fed may be inside
    /// a line, which must not be taken for a record of its own
    /// ([`IncrementalJsonlParser::resync_at_next_line`]). Drops any partial
    /// record, which is not reported.
    pub fn resync_at_next_line(&mut self) {
        let offset = self.parser.offset();
        self.reset(offset);
        self.resyncing_from = Some(offset);
    }

    /// Feed newly read bytes. Returns the complete records within the cap, as
    /// [`IncrementalJsonlParser::parse_new_content`] returns them, and the
    /// records left out whose newline has arrived.
    pub fn feed(&mut self, content: &[u8]) -> (Vec<(u64, String)>, Vec<OversizedRecord>) {
        let mut records = Vec::new();
        let mut oversized = Vec::new();
        for slice in content.chunks(FEED_SLICE_BYTES) {
            self.feed_slice(slice, &mut records, &mut oversized);
        }
        (records, oversized)
    }

    fn feed_slice(
        &mut self,
        mut slice: &[u8],
        records: &mut Vec<(u64, String)>,
        oversized: &mut Vec<OversizedRecord>,
    ) {
        if self.resyncing_from.is_some() {
            let Some(newline) = slice.iter().position(|byte| *byte == b'\n') else {
                self.parser.reset(self.parser.offset() + slice.len() as u64);
                return;
            };
            self.parser.reset(self.parser.offset() + newline as u64 + 1);
            self.resyncing_from = None;
            slice = &slice[newline + 1..];
        }
        if let Some(mut record) = self.skipping.take() {
            let Some(newline) = slice.iter().position(|byte| *byte == b'\n') else {
                record.bytes += slice.len() as u64;
                self.parser.reset(self.parser.offset() + slice.len() as u64);
                self.skipping = Some(record);
                return;
            };
            record.bytes += newline as u64;
            oversized.push(record);
            self.parser.reset(self.parser.offset() + newline as u64 + 1);
            slice = &slice[newline + 1..];
        }
        for (offset, record) in self.parser.parse_new_content(slice) {
            if record.len() > self.max_record_bytes {
                oversized.push(OversizedRecord {
                    offset,
                    bytes: record.len() as u64,
                });
            } else {
                records.push((offset, record));
            }
        }
        let held = self.held_bytes();
        if held > self.max_record_bytes as u64 {
            self.skipping = Some(OversizedRecord {
                offset: self.parser.complete_offset(),
                bytes: held,
            });
            // A new parser, not a reset one: a reset keeps the capacity the
            // dropped record grew the buffer to.
            self.parser = self.new_parser(self.parser.offset());
        }
    }
}

/// Where a watch that starts at the end of the log begins
/// ([`CopilotSessionWatcher::seed_from_prefix`]).
struct CopilotTailStart {
    /// The first byte the tail reads.
    offset: u64,
    /// Whether [`Self::offset`] is inside a line, whose rest the tail passes
    /// over.
    inside_a_line: bool,
}

/// Progress the watch loop reports back to its [`CopilotSessionWatcher`].
struct CopilotLoopProgress {
    has_partial_line: Arc<AtomicBool>,
    parse_failures: Arc<EntryParseFailures>,
    /// How the loop waits at the end of the file for more.
    tail_wake: TailWake,
}

/// Watches a Copilot `events.jsonl` semantic session stream.
#[derive(Debug)]
pub struct CopilotSessionWatcher {
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    offset: Arc<AtomicU64>,
    has_partial_line: Arc<AtomicBool>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    /// How the watch loop waits at the end of the file for more
    /// ([`SessionFileWatcher::set_tail_wake`]).
    tail_wake: TailWake,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SessionPathSnapshot {
    len: u64,
    modified: Option<SystemTime>,
    identity: Option<NativeSessionFileIdentity>,
}

impl SessionPathSnapshot {
    fn from_metadata(path: &Path, metadata: &std::fs::Metadata) -> Self {
        let identity = native_session_file_identity(path, metadata);
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            identity: identity.is_available().then_some(identity),
        }
    }
}

impl CopilotSessionWatcher {
    /// Create a watcher for a modern `events.jsonl` or legacy session JSONL.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            has_partial_line: Arc::new(AtomicBool::new(false)),
            parse_failures: EntryParseFailures::new(),
            tail_wake: TailWake::polling(),
            shutdown_tx: None,
        }
    }

    fn json_error(offset: u64, message: impl Into<String>) -> SessionWatcherError {
        SessionWatcherError::JsonParse {
            offset,
            message: message.into(),
        }
    }

    fn required_string<'a>(
        object: &'a Value,
        field: &str,
        offset: u64,
        event_type: &str,
    ) -> SessionWatcherResult<&'a str> {
        object.get(field).and_then(Value::as_str).ok_or_else(|| {
            Self::json_error(
                offset,
                format!("Copilot {event_type} record is missing string data.{field}"),
            )
        })
    }

    fn result_content(data: &Value, succeeded: bool) -> String {
        if !succeeded {
            if let Some(message) =
                data.get("error").and_then(|error| error.get("message")).and_then(Value::as_str)
            {
                return message.to_string();
            }
        }

        let Some(result) = data.get("result").and_then(Value::as_object) else {
            return String::new();
        };
        for text in [
            result.get("detailedContent").and_then(Value::as_str),
            result.get("content").and_then(Value::as_str),
        ]
        .into_iter()
        .flatten()
        {
            if !text.is_empty() {
                return text.to_string();
            }
        }

        if let Some(contents) = result.get("contents").and_then(Value::as_array) {
            let rendered = contents
                .iter()
                .filter_map(|content| {
                    content.get("text").and_then(Value::as_str).or_else(|| {
                        content
                            .get("resource")
                            .and_then(|resource| resource.get("text"))
                            .and_then(Value::as_str)
                    })
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !rendered.is_empty() {
                return rendered;
            }
        }

        // Images, audio, and binary resources are intentionally not rendered
        // into the text projection. In particular, never stringify the whole
        // result object and accidentally retain a base64 payload as tool text.
        String::new()
    }

    /// Why this reader deliberately projects `record`, one parsed
    /// `events.jsonl` line, to no event, or `None` when it converts the
    /// record or does not know its type. The import audit counts such a
    /// record as `ignored` under the reason (Native-Session-Migration.md R2,
    /// "Records not converted by design", has the table):
    ///
    /// - `system.message` is the system prompt: `Instructions`;
    /// - `assistant.turn_start` / `assistant.turn_end` mark a turn: `UiEvent`;
    /// - `session.model_change` and `session.shutdown` (the session's
    ///   totals) are runtime state;
    /// - `session.error` (`errorType`, `message`) is an error Copilot showed:
    ///   no AHR conversation event represents it;
    /// - an `assistant.message` or `assistant.reasoning` without text has
    ///   nothing to convert.
    pub fn no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        let data = record.get("data").unwrap_or(&Value::Null);
        let empty_content =
            || data.get("content").and_then(Value::as_str).is_some_and(str::is_empty);
        match record.get("type").and_then(Value::as_str)? {
            "system.message" => Some(IgnoredRecordReason::Instructions),
            "assistant.turn_start" | "assistant.turn_end" => Some(IgnoredRecordReason::UiEvent),
            "session.model_change" | "session.shutdown" => Some(IgnoredRecordReason::RuntimeState),
            "session.error" => Some(IgnoredRecordReason::ErrorNotice),
            "assistant.message" | "assistant.reasoning" if empty_content() => {
                Some(IgnoredRecordReason::EmptyContent)
            }
            _ => None,
        }
    }

    /// Parse one complete Copilot session-event record.
    ///
    /// Lifecycle, streaming-delta, and other non-semantic records intentionally
    /// produce no projected events. Copilot excludes streaming deltas from the
    /// persisted log, but ignoring them keeps this reader forward-compatible
    /// with captured/debug streams that may contain those schema variants.
    pub fn parse_line(
        json_line: &str,
        line_offset: u64,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let value: Value = serde_json::from_str(json_line)
            .map_err(|error| Self::json_error(line_offset, error.to_string()))?;
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Self::json_error(line_offset, "Copilot record is missing type"))?;
        let data = value.get("data").unwrap_or(&Value::Null);

        let entry_type = match event_type {
            "session.start" => {
                let session_id = Self::required_string(data, "sessionId", line_offset, event_type)?;
                let parsed_session_id = uuid::Uuid::parse_str(session_id).map_err(|error| {
                    Self::json_error(
                        line_offset,
                        format!("invalid Copilot session UUID {session_id:?}: {error}"),
                    )
                })?;
                if parsed_session_id.get_version() != Some(uuid::Version::Random) {
                    return Err(Self::json_error(
                        line_offset,
                        format!("Copilot session ID is not a UUID v4: {session_id:?}"),
                    ));
                }
                let _version = data.get("version").and_then(Value::as_f64).ok_or_else(|| {
                    Self::json_error(
                        line_offset,
                        "Copilot session.start record is missing numeric data.version",
                    )
                })?;
                let _producer = Self::required_string(data, "producer", line_offset, event_type)?;
                let _copilot_version =
                    Self::required_string(data, "copilotVersion", line_offset, event_type)?;
                let start_time = Self::required_string(data, "startTime", line_offset, event_type)?;
                DateTime::parse_from_rfc3339(start_time).map_err(|error| {
                    Self::json_error(
                        line_offset,
                        format!("invalid Copilot session startTime {start_time:?}: {error}"),
                    )
                })?;
                let cwd = data
                    .get("context")
                    .and_then(|context| context.get("cwd"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                Some(SessionEntryType::SessionHeader {
                    session_id: session_id.to_string(),
                    cwd: cwd.to_string(),
                    metadata: data.clone(),
                })
            }
            "user.message" => {
                let content = Self::required_string(data, "content", line_offset, event_type)?;
                Some(SessionEntryType::UserMessage {
                    content: content.to_string(),
                })
            }
            "assistant.message" => {
                let _message_id =
                    Self::required_string(data, "messageId", line_offset, event_type)?;
                let content = Self::required_string(data, "content", line_offset, event_type)?;
                (!content.is_empty()).then(|| SessionEntryType::AgentMessage {
                    content: content.to_string(),
                    is_thinking: false,
                })
            }
            "assistant.reasoning" => {
                let _reasoning_id =
                    Self::required_string(data, "reasoningId", line_offset, event_type)?;
                let content = Self::required_string(data, "content", line_offset, event_type)?;
                (!content.is_empty()).then(|| SessionEntryType::AgentMessage {
                    content: content.to_string(),
                    is_thinking: true,
                })
            }
            "tool.execution_start" => {
                let tool_id = Self::required_string(data, "toolCallId", line_offset, event_type)?;
                let tool_name = Self::required_string(data, "toolName", line_offset, event_type)?;
                Some(SessionEntryType::ToolUse {
                    tool_name: tool_name.to_string(),
                    tool_id: Some(tool_id.to_string()),
                    // The real 1.0.40 package has persisted string arguments for
                    // custom tools, despite a narrower generated TypeScript type.
                    args: data.get("arguments").cloned().unwrap_or(Value::Null),
                })
            }
            "tool.execution_complete" => {
                let tool_id = Self::required_string(data, "toolCallId", line_offset, event_type)?;
                let succeeded = data.get("success").and_then(Value::as_bool).ok_or_else(|| {
                    Self::json_error(
                        line_offset,
                        "Copilot tool.execution_complete record is missing boolean data.success",
                    )
                })?;
                Some(SessionEntryType::ToolResult {
                    tool_id: tool_id.to_string(),
                    content: Self::result_content(data, succeeded),
                    is_error: !succeeded,
                })
            }
            _ => None,
        };

        let Some(entry_type) = entry_type else {
            return Ok(Vec::new());
        };

        let event_id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| Self::json_error(line_offset, "Copilot record is missing string id"))?;
        let parsed_event_id = uuid::Uuid::parse_str(event_id).map_err(|error| {
            Self::json_error(
                line_offset,
                format!("invalid Copilot event UUID {event_id:?}: {error}"),
            )
        })?;
        if parsed_event_id.get_version() != Some(uuid::Version::Random) {
            return Err(Self::json_error(
                line_offset,
                format!("Copilot event ID is not a UUID v4: {event_id:?}"),
            ));
        }
        let timestamp = value.get("timestamp").and_then(Value::as_str).ok_or_else(|| {
            Self::json_error(line_offset, "Copilot record is missing string timestamp")
        })?;
        let detected_at = DateTime::parse_from_rfc3339(timestamp)
            .map_err(|error| {
                Self::json_error(
                    line_offset,
                    format!("invalid Copilot event timestamp {timestamp:?}: {error}"),
                )
            })?
            .with_timezone(&Utc);
        match value.get("parentId") {
            Some(Value::Null) => {}
            Some(Value::String(parent_id)) => {
                uuid::Uuid::parse_str(parent_id).map_err(|error| {
                    Self::json_error(
                        line_offset,
                        format!("invalid Copilot parent event UUID {parent_id:?}: {error}"),
                    )
                })?;
            }
            _ => {
                return Err(Self::json_error(
                    line_offset,
                    "Copilot record is missing string-or-null parentId",
                ));
            }
        }

        let mut event = SessionFileEvent::new(
            event_id.to_string(),
            entry_type,
            line_offset,
            AgentType::Copilot,
        )
        .with_raw_json(json_line.to_string());
        event.detected_at = detected_at;
        // `parentToolCallId` is the correlation key expected by the existing
        // fusion/UI projection. Copilot 1.0.40 deprecates it in favor of the
        // top-level `agentId`; retain the latter when the older correlation is
        // absent so sub-agent provenance is not discarded.
        if let Some(sub_agent_id) = data
            .get("parentToolCallId")
            .and_then(Value::as_str)
            .or_else(|| value.get("agentId").and_then(Value::as_str))
            .filter(|id| !id.is_empty())
        {
            event.sub_agent_id = Some(sub_agent_id.to_string());
        }
        Ok(vec![event])
    }

    /// Where a watch that starts at the end of the log begins: just past the
    /// last complete line of the log as it stands. The ids of the events
    /// before it go into `seen`, without the events being forwarded, so that
    /// a later replay of them is suppressed.
    ///
    /// The seed reads only the last [`JsonlFramingLimits::max_session_read_bytes`]
    /// of the log, a slice at a time through the record cap
    /// ([`COPILOT_FRAMING_LIMITS`]), never the whole log (SEC-680/SEC-681,
    /// #681): an event before that is not suppressed should the log replay
    /// it. A record the seed leaves out is history, and is not reported. When
    /// those bytes hold no line end at all (they are all one line, which the
    /// framing skips anyway), the tail starts inside that line, at the first
    /// byte read, and `inside_a_line` says so: the tail then passes over the
    /// rest of the line.
    async fn seed_from_prefix(
        file: &mut File,
        seen: &mut HashSet<String>,
    ) -> std::io::Result<CopilotTailStart> {
        let limits = COPILOT_FRAMING_LIMITS;
        let end = file.metadata().await?.len();
        let start = prefix_seed_start(end, &limits);
        file.seek(SeekFrom::Start(start)).await?;
        let mut seed = IncrementalJsonlParser::with_limits(start, limits);
        if start > 0 {
            seed.resync_at_next_line();
        }
        seed.read_records_from(file, end - start, |_, line| {
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if let Some(event_id) = value.get("id").and_then(Value::as_str) {
                    seen.insert(event_id.to_string());
                }
            }
        })
        .await?;
        let offset = seed.complete_offset();
        Ok(CopilotTailStart {
            offset,
            inside_a_line: start > 0 && offset == start,
        })
    }

    /// The (at most [`CONSUMED_TAIL_VERIFY_BYTES`]) bytes of the log just
    /// before `offset`: the consumed tail of a watch that starts there.
    async fn bytes_before(file: &mut File, offset: u64) -> std::io::Result<Vec<u8>> {
        let len = usize::try_from(offset).map_or(CONSUMED_TAIL_VERIFY_BYTES, |offset| {
            offset.min(CONSUMED_TAIL_VERIFY_BYTES)
        });
        let mut bytes = vec![0_u8; len];
        file.seek(SeekFrom::Start(offset - len as u64)).await?;
        file.read_exact(&mut bytes).await?;
        Ok(bytes)
    }

    fn extend_consumed_tail(consumed_tail: &mut Vec<u8>, bytes: &[u8]) {
        const VERIFY_BYTES: usize = CONSUMED_TAIL_VERIFY_BYTES;
        if bytes.len() >= VERIFY_BYTES {
            consumed_tail.clear();
            consumed_tail.extend_from_slice(&bytes[bytes.len() - VERIFY_BYTES..]);
            return;
        }
        let excess = consumed_tail.len().saturating_add(bytes.len()).saturating_sub(VERIFY_BYTES);
        if excess > 0 {
            consumed_tail.drain(..excess);
        }
        consumed_tail.extend_from_slice(bytes);
    }

    async fn consumed_tail_matches(
        session_path: &Path,
        current_offset: u64,
        consumed_tail: &[u8],
    ) -> std::io::Result<bool> {
        let verify_len =
            consumed_tail.len().min(usize::try_from(current_offset).unwrap_or(usize::MAX));
        if verify_len == 0 {
            return Ok(true);
        }
        let mut current_file = open_session_file_async(session_path).await?;
        current_file.seek(SeekFrom::Start(current_offset - verify_len as u64)).await?;
        let mut actual = vec![0_u8; verify_len];
        current_file.read_exact(&mut actual).await?;
        Ok(actual == consumed_tail[consumed_tail.len() - verify_len..])
    }

    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        progress: CopilotLoopProgress,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let CopilotLoopProgress {
            has_partial_line,
            parse_failures,
            tail_wake,
        } = progress;
        // Records are framed within the record cap (#681), and each record
        // the framing leaves out or skips is counted as a failed entry.
        let mut parser = CappedJsonlFraming::new(0, COPILOT_RECORD_BUDGET.max_item_bytes)
            .counting_failures_in(Arc::clone(&parse_failures), "CopilotSessionWatcher");
        let mut buffer = vec![0_u8; 8192];
        let mut seen_event_ids = HashSet::new();
        let mut consumed_tail = Vec::new();

        let mut file = loop {
            if !running.load(Ordering::Relaxed) || shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            match open_session_file_async(&session_path).await {
                Ok(file) => break file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        path = %session_path.display(),
                        "Copilot session log does not exist yet"
                    );
                }
                Err(error) => {
                    warn!(
                        path = %session_path.display(),
                        %error,
                        "failed to open Copilot session log"
                    );
                }
            }
            tail_wake.wait().await;
        };
        let mut path_snapshot = file
            .metadata()
            .await
            .ok()
            .map(|metadata| SessionPathSnapshot::from_metadata(&session_path, &metadata));

        if start_from_end {
            let seeded = async {
                let start = Self::seed_from_prefix(&mut file, &mut seen_event_ids).await?;
                let before = Self::bytes_before(&mut file, start.offset).await?;
                file.seek(SeekFrom::Start(start.offset)).await?;
                Ok::<_, std::io::Error>((start, before))
            }
            .await;
            match seeded {
                Ok((start, before)) => {
                    parser.reset(start.offset);
                    if start.inside_a_line {
                        parser.resync_at_next_line();
                    }
                    offset.store(start.offset, Ordering::Relaxed);
                    Self::extend_consumed_tail(&mut consumed_tail, &before);
                }
                Err(error) => {
                    warn!(%error, "failed to inspect Copilot session log before tailing");
                }
            }
        }

        loop {
            if !running.load(Ordering::Relaxed) || shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            let current_offset = offset.load(Ordering::Relaxed);
            // A path-metadata change may be an append, Copilot's in-place
            // rewind, or an atomic pathname replacement. Verify a bounded tail
            // of bytes already consumed before deciding that `current_offset`
            // is still safe. This catches a truncate-and-regrow race even when
            // the final length is at least the old offset.
            match tokio::fs::metadata(&session_path).await {
                Ok(metadata) => {
                    let current_snapshot =
                        SessionPathSnapshot::from_metadata(&session_path, &metadata);
                    if path_snapshot != Some(current_snapshot) {
                        let prefix_matches = current_snapshot.len >= current_offset
                            && match Self::consumed_tail_matches(
                                &session_path,
                                current_offset,
                                &consumed_tail,
                            )
                            .await
                            {
                                Ok(matches) => matches,
                                Err(error) => {
                                    warn!(
                                        %error,
                                        "failed to verify consumed Copilot session prefix"
                                    );
                                    false
                                }
                            };
                        let resume_offset = if prefix_matches { current_offset } else { 0 };
                        match open_session_file_async(&session_path).await {
                            Ok(mut reopened) => {
                                if let Err(error) =
                                    reopened.seek(SeekFrom::Start(resume_offset)).await
                                {
                                    warn!(%error, "failed to seek changed Copilot session log");
                                } else {
                                    file = reopened;
                                    if resume_offset == 0 && current_offset != 0 {
                                        parser.reset(0);
                                        offset.store(0, Ordering::Relaxed);
                                        has_partial_line.store(false, Ordering::Relaxed);
                                        consumed_tail.clear();
                                    }
                                    path_snapshot = Some(current_snapshot);
                                }
                            }
                            Err(error) => {
                                warn!(%error, "failed to re-open changed Copilot session log");
                            }
                        }
                    }
                }
                Err(error) => {
                    trace!(%error, "failed to stat Copilot session log");
                }
            }

            let current_offset = offset.load(Ordering::Relaxed);
            if let Err(error) = file.seek(SeekFrom::Start(current_offset)).await {
                warn!(%error, "failed to seek Copilot session log");
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    tail_wake.wait().await;
                }
                Ok(bytes_read) => {
                    Self::extend_consumed_tail(&mut consumed_tail, &buffer[..bytes_read]);
                    let (records, oversized) = parser.feed(&buffer[..bytes_read]);
                    for record in oversized {
                        parse_failures.record(
                            "CopilotSessionWatcher",
                            Some(record.offset),
                            &record,
                        );
                    }
                    for (line_offset, json_line) in records {
                        match Self::parse_line(&json_line, line_offset) {
                            Ok(events) => {
                                for event in events {
                                    if !seen_event_ids.insert(event.event_id.clone()) {
                                        trace!(
                                            event_id = %event.event_id,
                                            "suppressed replayed Copilot session event"
                                        );
                                        continue;
                                    }
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(error) => {
                                parse_failures.record(
                                    "CopilotSessionWatcher",
                                    error.offset(),
                                    &error,
                                );
                            }
                        }
                    }
                    offset.store(parser.offset(), Ordering::Relaxed);
                    has_partial_line.store(parser.has_partial_line(), Ordering::Relaxed);
                }
                Err(error) => {
                    warn!(%error, "failed to read Copilot session log");
                    path_snapshot = None;
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for CopilotSessionWatcher {
    fn drop(&mut self) {
        if self.shutdown_tx.is_some() {
            self.tail_wake.interrupt();
        }
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for CopilotSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Copilot
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        if self.running.swap(true, Ordering::Relaxed) {
            return Err(SessionWatcherError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Copilot session watcher is already running",
            )));
        }

        let (event_tx, event_rx) = mpsc::channel(100);
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
        self.shutdown_tx = Some(shutdown_tx);

        tokio::spawn(Self::watch_loop(
            self.session_path.clone(),
            Arc::clone(&self.running),
            Arc::clone(&self.offset),
            CopilotLoopProgress {
                has_partial_line: Arc::clone(&self.has_partial_line),
                parse_failures: Arc::clone(&self.parse_failures),
                tail_wake: self.tail_wake.clone(),
            },
            event_tx,
            shutdown_rx,
            start_from_end,
        ));
        debug!(path = %self.session_path.display(), "started Copilot session watcher");
        Ok(event_rx)
    }

    async fn stop(&mut self) -> SessionWatcherResult<()> {
        self.running.store(false, Ordering::Relaxed);
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(()).await;
        }
        self.tail_wake.interrupt();
        debug!(path = %self.session_path.display(), "stopped Copilot session watcher");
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

    fn is_caught_up(&self) -> bool {
        !self.has_partial_line.load(Ordering::Relaxed)
            && match std::fs::metadata(&self.session_path) {
                Ok(metadata) => self.current_offset() == metadata.len(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                Err(_) => false,
            }
    }

    /// Every byte has been read. A partial last line keeps `is_caught_up`
    /// waiting for its newline; in a complete file that newline never comes,
    /// so a one-shot read stops here and the partial line stays unread.
    fn has_read_to_end(&self) -> bool {
        super::byte_offset_reached_end(&self.session_path, self.current_offset())
    }

    fn set_tail_wake(&mut self, wake: TailWake) {
        self.tail_wake = wake;
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::Write as _;

    use anyhow::{Context, Result, ensure};
    use serde_json::json;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Duration, timeout};
    use uuid::Uuid;

    use super::*;
    use crate::session_watchers::{create_watcher_for_path, infer_agent_type_from_path};

    struct PersistentTestLog {
        path: PathBuf,
    }

    impl PersistentTestLog {
        fn new(name: &str) -> Result<Self> {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/copilot-session-watcher");
            std::fs::create_dir_all(&directory).with_context(|| {
                format!("create persistent log directory {}", directory.display())
            })?;
            let path = directory.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                Uuid::new_v4()
            ));
            std::fs::write(&path, "Copilot watcher regression log\n")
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
            format!("persistent log: {}", self.path.display())
        }
    }

    fn event_line(event_type: &str, data: Value, id: &str) -> String {
        json!({
            "type": event_type,
            "data": data,
            "id": id,
            "timestamp": "2026-08-16T10:11:12.345Z",
            "parentId": null
        })
        .to_string()
    }

    async fn receive_event(
        receiver: &mut mpsc::Receiver<SessionFileEvent>,
        log: &PersistentTestLog,
    ) -> Result<SessionFileEvent> {
        timeout(Duration::from_secs(3), receiver.recv())
            .await
            .with_context(|| format!("timed out waiting for watcher event; {}", log.hint()))?
            .with_context(|| format!("watcher channel closed; {}", log.hint()))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_installed_1_0_40_semantic_records() -> Result<()> {
        let log = PersistentTestLog::new("parse-installed-format")?;
        let records = [
            event_line(
                "session.start",
                json!({
                    "sessionId": "b249515d-4787-4042-8f34-d1a848fb4f03",
                    "version": 1,
                    "producer": "copilot-agent",
                    "copilotVersion": "1.0.40",
                    "startTime": "2026-08-16T10:11:12.300Z",
                    "context": {"cwd": "/isolated/worktree"}
                }),
                "10000000-0000-4000-8000-000000000001",
            ),
            event_line(
                "user.message",
                json!({"content": "Create a compass 🧭"}),
                "10000000-0000-4000-8000-000000000002",
            ),
            event_line(
                "assistant.reasoning",
                json!({
                    "reasoningId": "reasoning-1",
                    "content": "I should inspect the workspace."
                }),
                "10000000-0000-4000-8000-000000000003",
            ),
            event_line(
                "assistant.message",
                json!({"messageId": "m1", "content": "Done."}),
                "10000000-0000-4000-8000-000000000004",
            ),
            event_line(
                "tool.execution_start",
                json!({
                    "toolCallId": "call-1",
                    "toolName": "apply_patch",
                    "arguments": "*** Begin Patch"
                }),
                "10000000-0000-4000-8000-000000000005",
            ),
            event_line(
                "tool.execution_complete",
                json!({
                    "toolCallId": "call-1",
                    "success": true,
                    "result": {"content": "Applied", "detailedContent": "Applied cleanly"}
                }),
                "10000000-0000-4000-8000-000000000006",
            ),
            event_line(
                "tool.execution_complete",
                json!({
                    "toolCallId": "call-2",
                    "success": false,
                    "error": {"message": "permission denied", "code": "EACCES"}
                }),
                "10000000-0000-4000-8000-000000000007",
            ),
        ];

        let events = records
            .iter()
            .enumerate()
            .map(|(index, record)| CopilotSessionWatcher::parse_line(record, index as u64 * 100))
            .collect::<SessionWatcherResult<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        log.note(format!("projected events: {events:#?}"))?;

        ensure!(events.len() == 7, "wrong event count; {}", log.hint());
        ensure!(
            matches!(
                &events[0].entry_type,
                SessionEntryType::SessionHeader { session_id, cwd, metadata }
                    if session_id == "b249515d-4787-4042-8f34-d1a848fb4f03"
                        && cwd == "/isolated/worktree"
                        && metadata["copilotVersion"] == "1.0.40"
            ),
            "session header mismatch; {}",
            log.hint()
        );
        ensure!(
            matches!(&events[1].entry_type, SessionEntryType::UserMessage { content } if content == "Create a compass 🧭"),
            "user projection mismatch; {}",
            log.hint()
        );
        ensure!(
            matches!(&events[2].entry_type, SessionEntryType::AgentMessage { content, is_thinking } if content == "I should inspect the workspace." && *is_thinking),
            "reasoning projection mismatch; {}",
            log.hint()
        );
        ensure!(
            matches!(&events[3].entry_type, SessionEntryType::AgentMessage { content, is_thinking } if content == "Done." && !*is_thinking),
            "assistant projection mismatch; {}",
            log.hint()
        );
        ensure!(
            matches!(&events[4].entry_type, SessionEntryType::ToolUse { tool_name, tool_id, args } if tool_name == "apply_patch" && tool_id.as_deref() == Some("call-1") && args == "*** Begin Patch"),
            "tool-start projection mismatch; {}",
            log.hint()
        );
        ensure!(
            matches!(&events[5].entry_type, SessionEntryType::ToolResult { tool_id, content, is_error } if tool_id == "call-1" && content == "Applied cleanly" && !*is_error),
            "tool-success projection mismatch; {}",
            log.hint()
        );
        ensure!(
            matches!(&events[6].entry_type, SessionEntryType::ToolResult { tool_id, content, is_error } if tool_id == "call-2" && content == "permission denied" && *is_error),
            "tool-error projection mismatch; {}",
            log.hint()
        );
        ensure!(
            events.iter().all(|event| event.agent_type == AgentType::Copilot),
            "wrong projected agent type; {}",
            log.hint()
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn buffers_partial_multibyte_record_until_newline() -> Result<()> {
        let log = PersistentTestLog::new("partial-multibyte-record")?;
        let temp = TempDir::new()?;
        let path = temp.path().join("events.jsonl");
        fs::write(&path, b"").await?;

        let mut watcher = CopilotSessionWatcher::new(path.clone());
        let mut receiver = watcher.start(false).await?;
        let record = event_line(
            "assistant.message",
            json!({"messageId": "m1", "content": "Navigation 🧭 ready"}),
            "20000000-0000-4000-8000-000000000001",
        );
        let bytes = format!("{record}\n").into_bytes();
        let emoji_start = bytes
            .windows("🧭".len())
            .position(|window| window == "🧭".as_bytes())
            .context("fixture contains compass emoji")?;
        let split = emoji_start + 1;
        let mut file = fs::OpenOptions::new().append(true).open(&path).await?;
        file.write_all(&bytes[..split]).await?;
        file.flush().await?;
        log.note(format!("wrote first {split} of {} bytes", bytes.len()))?;

        ensure!(
            timeout(Duration::from_millis(250), receiver.recv()).await.is_err(),
            "partial record emitted an event; {}",
            log.hint()
        );
        ensure!(
            !watcher.is_caught_up(),
            "partial record reported caught up; {}",
            log.hint()
        );

        file.write_all(&bytes[split..]).await?;
        file.flush().await?;
        let event = receive_event(&mut receiver, &log).await?;
        log.note(format!("received completed event: {event:#?}"))?;
        watcher.stop().await?;

        ensure!(
            matches!(event.entry_type, SessionEntryType::AgentMessage { content, is_thinking: false } if content == "Navigation 🧭 ready"),
            "completed record projection mismatch; {}",
            log.hint()
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn start_from_end_skips_complete_history_but_finishes_existing_partial_record()
    -> Result<()> {
        let log = PersistentTestLog::new("start-from-end-partial-boundary")?;
        let temp = TempDir::new()?;
        let path = temp.path().join("events.jsonl");
        let historical = event_line(
            "user.message",
            json!({"content": "historical request"}),
            "25000000-0000-4000-8000-000000000001",
        );
        let partial = event_line(
            "assistant.message",
            json!({"messageId": "m-partial", "content": "completed after watch start"}),
            "25000000-0000-4000-8000-000000000002",
        );
        fs::write(&path, format!("{historical}\n{partial}")).await?;

        let mut watcher = CopilotSessionWatcher::new(path.clone());
        let mut receiver = watcher.start(true).await?;
        ensure!(
            timeout(Duration::from_millis(250), receiver.recv()).await.is_err(),
            "start_from_end replayed complete history or emitted a partial record; {}",
            log.hint()
        );

        let mut file = fs::OpenOptions::new().append(true).open(&path).await?;
        file.write_all(b"\n").await?;
        file.flush().await?;
        let completed = receive_event(&mut receiver, &log).await?;
        ensure!(
            matches!(
                completed.entry_type,
                SessionEntryType::AgentMessage { content, is_thinking: false }
                    if content == "completed after watch start"
            ),
            "existing partial record was not completed at the tail boundary; {}",
            log.hint()
        );

        let live = event_line(
            "user.message",
            json!({"content": "live request"}),
            "25000000-0000-4000-8000-000000000003",
        );
        file.write_all(format!("{live}\n").as_bytes()).await?;
        file.flush().await?;
        let live = receive_event(&mut receiver, &log).await?;
        ensure!(
            matches!(live.entry_type, SessionEntryType::UserMessage { content } if content == "live request"),
            "new post-start record was not emitted; {}",
            log.hint()
        );
        ensure!(
            timeout(Duration::from_millis(250), receiver.recv()).await.is_err(),
            "complete historical record replayed after the live tail; {}",
            log.hint()
        );
        log.note(format!("final_offset={}", watcher.current_offset()))?;
        watcher.stop().await?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rejects_invalid_schema_ids_and_avoids_binary_tool_result_stringification() -> Result<()> {
        let log = PersistentTestLog::new("schema-identities-and-tool-results")?;
        let mut subagent_record = serde_json::from_str::<Value>(&event_line(
            "assistant.message",
            json!({"messageId": "m-sub", "content": "delegated result"}),
            "26000000-0000-4000-8000-000000000001",
        ))?;
        subagent_record["agentId"] = Value::String("copilot-subagent-1".to_string());
        let subagent = CopilotSessionWatcher::parse_line(&subagent_record.to_string(), 10)?
            .into_iter()
            .next()
            .context("sub-agent record projected no event")?;

        let binary_result = event_line(
            "tool.execution_complete",
            json!({
                "toolCallId": "call-binary",
                "success": true,
                "result": {
                    "content": "",
                    "contents": [{"type": "image", "data": "BASE64_MUST_NOT_LEAK", "mimeType": "image/png"}]
                }
            }),
            "26000000-0000-4000-8000-000000000002",
        );
        let binary = CopilotSessionWatcher::parse_line(&binary_result, 20)?
            .into_iter()
            .next()
            .context("binary tool result projected no event")?;

        let invalid_id = event_line("user.message", json!({"content": "invalid"}), "not-a-uuid");
        let mut invalid_timestamp = serde_json::from_str::<Value>(&event_line(
            "user.message",
            json!({"content": "invalid"}),
            "26000000-0000-4000-8000-000000000003",
        ))?;
        invalid_timestamp["timestamp"] = Value::String("not-a-timestamp".to_string());
        let invalid_id_error = CopilotSessionWatcher::parse_line(&invalid_id, 30);
        let invalid_timestamp_error =
            CopilotSessionWatcher::parse_line(&invalid_timestamp.to_string(), 40);
        log.note(format!(
            "subagent={subagent:#?}\nbinary={binary:#?}\ninvalid_id={invalid_id_error:?}\ninvalid_timestamp={invalid_timestamp_error:?}"
        ))?;

        ensure!(
            subagent.sub_agent_id.as_deref() == Some("copilot-subagent-1"),
            "top-level Copilot agentId was discarded; {}",
            log.hint()
        );
        ensure!(
            matches!(
                binary.entry_type,
                SessionEntryType::ToolResult { content, is_error: false, .. }
                    if content.is_empty() && !content.contains("BASE64_MUST_NOT_LEAK")
            ),
            "binary Copilot tool result was stringified into semantic text; {}",
            log.hint()
        );
        ensure!(
            invalid_id_error.is_err() && invalid_timestamp_error.is_err(),
            "invalid Copilot envelope identity/timestamp was accepted; {}",
            log.hint()
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn follows_atomic_replacement_and_rewrite_without_cross_session_leakage() -> Result<()> {
        let log = PersistentTestLog::new("replacement-rewrite-isolation")?;
        let temp = TempDir::new()?;
        let session_a = temp.path().join("session-state/30000000-0000-4000-8000-000000000001");
        let session_b = temp.path().join("session-state/30000000-0000-4000-8000-000000000002");
        fs::create_dir_all(&session_a).await?;
        fs::create_dir_all(&session_b).await?;
        let retained = event_line(
            "user.message",
            json!({"content": "first request"}),
            "30000000-0000-4000-8000-000000000004",
        );
        let original_answer = event_line(
            "assistant.message",
            json!({"messageId": "m1", "content": "first answer"}),
            "30000000-0000-4000-8000-000000000005",
        );
        let replacement_contents = format!("{retained}\n{original_answer}\n");
        let watched_path = session_a.join("events.jsonl");
        // Use a consumed placeholder with the exact replacement length. A
        // watcher that compares only file size would remain parked at EOF on
        // the old inode and miss every semantic event.
        let mut placeholder = vec![b' '; replacement_contents.len()];
        *placeholder.last_mut().context("non-empty replacement fixture")? = b'\n';
        fs::write(&watched_path, placeholder).await?;

        let mut watcher = CopilotSessionWatcher::new(watched_path.clone());
        let mut receiver = watcher.start(false).await?;
        let foreign = event_line(
            "assistant.message",
            json!({"messageId": "foreign", "content": "wrong session"}),
            "30000000-0000-4000-8000-000000000003",
        );
        fs::write(session_b.join("events.jsonl"), format!("{foreign}\n")).await?;
        ensure!(
            timeout(Duration::from_millis(250), receiver.recv()).await.is_err(),
            "watcher leaked an event from another session; {}",
            log.hint()
        );

        let replacement_path = session_a.join("events.replacement");
        fs::write(&replacement_path, replacement_contents).await?;
        #[cfg(windows)]
        fs::remove_file(&watched_path).await?;
        fs::rename(&replacement_path, &watched_path).await?;

        let first = receive_event(&mut receiver, &log).await?;
        let second = receive_event(&mut receiver, &log).await?;
        ensure!(
            matches!(first.entry_type, SessionEntryType::UserMessage { ref content } if content == "first request"),
            "replacement user event mismatch; {}",
            log.hint()
        );
        ensure!(
            matches!(second.entry_type, SessionEntryType::AgentMessage { ref content, is_thinking: false } if content == "first answer"),
            "replacement assistant event mismatch; {}",
            log.hint()
        );

        // Copilot's rewind implementation uses writeFile with a retained event
        // prefix. Rescanning must suppress that retained UUID while still
        // delivering an event appended after the rewrite.
        fs::write(&watched_path, format!("{retained}\n")).await?;
        timeout(Duration::from_secs(3), async {
            while watcher.current_offset() != (retained.len() + 1) as u64 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .with_context(|| format!("watcher did not observe rewrite; {}", log.hint()))?;
        let revised_answer = event_line(
            "assistant.message",
            json!({"messageId": "m2", "content": "revised answer"}),
            "30000000-0000-4000-8000-000000000006",
        );
        let mut file = fs::OpenOptions::new().append(true).open(&watched_path).await?;
        file.write_all(format!("{revised_answer}\n").as_bytes()).await?;
        file.flush().await?;

        let revised = receive_event(&mut receiver, &log).await?;
        ensure!(
            matches!(revised.entry_type, SessionEntryType::AgentMessage { ref content, is_thinking: false } if content == "revised answer"),
            "post-rewrite event mismatch; {}",
            log.hint()
        );
        ensure!(
            timeout(Duration::from_millis(250), receiver.recv()).await.is_err(),
            "retained event replayed after rewrite; {}",
            log.hint()
        );
        log.note(format!(
            "replacement and rewrite completed at byte offset {}",
            watcher.current_offset()
        ))?;
        watcher.stop().await?;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn infers_posix_windows_legacy_and_rejects_metadata_paths() -> Result<()> {
        let log = PersistentTestLog::new("path-inference")?;
        let valid_paths = [
            "/isolated/copilot-root/session-state/40000000-0000-4000-8000-000000000001/events.jsonl",
            r"C:\Users\alice\AppData\Local\Copilot\session-state\40000000-0000-4000-8000-000000000002\events.jsonl",
            "/custom/root/session-state/40000000-0000-4000-8000-000000000003.jsonl",
            r"D:\isolated\session-state\40000000-0000-4000-8000-000000000004.jsonl",
        ];
        for path in valid_paths {
            let inferred = infer_agent_type_from_path(Path::new(path));
            log.note(format!("{path} -> {inferred:?}"))?;
            ensure!(
                inferred == AgentType::Copilot,
                "failed to infer {path}; {}",
                log.hint()
            );
            let (watcher, factory_type) = create_watcher_for_path(path).await?;
            ensure!(
                factory_type == AgentType::Copilot
                    && watcher.agent_type() == AgentType::Copilot
                    && watcher.session_path() == Path::new(path),
                "factory mismatch for {path}; {}",
                log.hint()
            );
        }

        let invalid_paths = [
            "/isolated/session-state/40000000-0000-4000-8000-000000000001/workspace.yaml",
            "/isolated/session-state/not-a-uuid/events.jsonl",
            "/isolated/other/40000000-0000-4000-8000-000000000001/events.jsonl",
            "/tmp/events.jsonl",
        ];
        for path in invalid_paths {
            let inferred = infer_agent_type_from_path(Path::new(path));
            log.note(format!("{path} -> {inferred:?}"))?;
            ensure!(
                matches!(inferred, AgentType::Unknown(_)),
                "misclassified non-Copilot path {path}; {}",
                log.hint()
            );
        }
        Ok(())
    }

    /// FSA2 round E (FSA1 class 10, high-mem-server's Copilot 1.0.40
    /// shapes): each record that projects to no event names its reason, so
    /// the import audit counts it as `ignored` rather than as a lost
    /// `no-event`; a record that converts, and a type the reader does not
    /// know, name none.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_records_without_an_event_name_their_reason() -> Result<()> {
        let id = "40000000-0000-4000-8000-0000000000e1";
        let cases = [
            (
                event_line(
                    "system.message",
                    json!({"role": "system", "content": "x"}),
                    id,
                ),
                Some("instructions"),
            ),
            (
                event_line(
                    "assistant.turn_start",
                    json!({"turnId": "0", "interactionId": "i"}),
                    id,
                ),
                Some("ui-event"),
            ),
            (
                event_line("assistant.turn_end", json!({"turnId": "0"}), id),
                Some("ui-event"),
            ),
            (
                event_line("session.model_change", json!({"newModel": "m"}), id),
                Some("runtime-state"),
            ),
            (
                event_line("session.shutdown", json!({"shutdownType": "routine"}), id),
                Some("runtime-state"),
            ),
            (
                event_line(
                    "session.error",
                    json!({"errorType": "e", "message": "x"}),
                    id,
                ),
                Some("error-notice"),
            ),
            (
                event_line(
                    "assistant.message",
                    json!({"messageId": "m", "content": ""}),
                    id,
                ),
                Some("empty-content"),
            ),
            (
                event_line(
                    "assistant.message",
                    json!({"messageId": "m", "content": "hi"}),
                    id,
                ),
                None,
            ),
            (
                event_line("user.message", json!({"content": "hi"}), id),
                None,
            ),
            (event_line("session.future_event", json!({}), id), None),
        ];
        for (line, expected) in cases {
            let record: Value = serde_json::from_str(&line)?;
            let reason = CopilotSessionWatcher::no_event_reason(&record);
            ensure!(
                reason.map(IgnoredRecordReason::as_str) == expected,
                "{line}: {reason:?}, expected {expected:?}"
            );
            if reason.is_some() {
                ensure!(
                    CopilotSessionWatcher::parse_line(&line, 0)?.is_empty(),
                    "an ignored record converts to nothing: {line}"
                );
            }
        }
        Ok(())
    }
}
