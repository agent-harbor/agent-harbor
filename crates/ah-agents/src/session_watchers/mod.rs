// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session File Watchers for Agent Message Monitoring
//!
//! This module provides infrastructure for monitoring agent session files and parsing
//! new entries as they're written. This complements PTY-based message detection by
//! providing structured JSON data directly from the agent's native session files.
//!
//! # Architecture
//!
//! ```text
//! Agent writes to session file
//!         │
//!         ▼
//! ┌─────────────────────┐
//! │  SessionFileWatcher │ ── inotify/FSEvents
//! │  (trait impl)       │
//! └─────────┬───────────┘
//!           │
//!           ▼
//! ┌─────────────────────┐
//! │ IncrementalJsonlParser │
//! │ (tracks file offset)   │
//! └─────────┬───────────┘
//!           │
//!           ▼
//! ┌─────────────────────┐
//! │  SessionFileEvent   │
//! │  (parsed entry)     │
//! └─────────────────────┘
//! ```
//!
//! # Session File Locations
//!
//! | Agent | Session File Pattern |
//! |-------+----------------------|
//! | Claude Code | `~/.claude/projects/<encoded-path>/<session-id>.jsonl` |
//! | Codex | `~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl` |
//! | GitHub Copilot | `<COPILOT_HOME or ~/.copilot>/session-state/<session-id>/events.jsonl` |
//! | Goose | `<goose sessions dir>/sessions.db` (current, shared SQLite/WAL) or legacy `YYYYMMDD_HHMMSS.jsonl` (platform-specific directory; see `ah_core::agent_paths`) |
//! | Grok Build | `~/.grok/sessions/<encoded-cwd>/<session-uuid>/chat_history.jsonl` |
//! | Muse Code | `$XDG_DATA_HOME/muse/sessions/<YYYY>/<MM>/<DD>/<session-uuid>/session.jsonl` (`XDG_DATA_HOME` defaults to `~/.local/share` on macOS too; child sessions under `<session-uuid>/subagent/<child-uuid>/session.jsonl`) |
//! | ZCode | `<data root>/.zcode/cli/db/db.sqlite` (one SQLite/WAL store for every session; `<data root>` = `ZCODE_DATA_BASE_DIR`, else `HOME`; OpenCode's message/part schema, read by [`zcode`]) |
//! | MiniMax Code | `<data-dir>/v2/sessions/<YYYY>/<MM>/<DD>/<HH>-<mm>-<ss>-<mmm>-session_<b64>/messages.jsonl` (`<data-dir>` = `MINIMAX_DATA_DIR`, default `~/.minimax`; read by [`minimax_code`]) |
//! | OpenCode | `<data>/opencode.db` (current) or `<data>/storage/session/{projectID}/ses_*.json` (1.1.x), `<data>` = `$XDG_DATA_HOME/opencode` on every platform (default `~/.local/share/opencode`; see `ah_core::agent_paths`) |
//! | Cursor | `~/.cursor/chats/<md5(cwd)>/<id>/store.db` (CLI store), `~/.cursor/projects/<slug>/agent-transcripts/<id>/<id>.jsonl` (lossy transcript), or one conversation of `<Cursor user dir>/globalStorage/state.vscdb` (IDE); see `crate::cursor_session` |
//! | VS Code Copilot Chat | `<VS Code user dir>/workspaceStorage/<window>/chatSessions/<id>.json` (flat, before 1.109) or `.jsonl` (mutation log), or `globalStorage/emptyWindowChatSessions/<id>.json[l]`; see `crate::copilot_chat_session` |
//! | Windsurf | `~/.codeium/windsurf/cascade/<id>.pb` (a sealed Cascade trajectory, read as AntiGravity's IDE `.pb`; `crate::windsurf_session`) |
//! | Zed | `<Zed data dir>/threads/threads.db` (many threads), the legacy `threads/threads-db.1.mdb/data.mdb` (LMDB), or a text thread `conversations/*.zed.json`; see `crate::zed_session` |
//! | AntiGravity (`agy`) | `~/.gemini/<root>/brain/<conversation-id>/.system_generated/logs/transcript_full.jsonl` (complete) or `transcript.jsonl` (lossy: long fields elided); `<root>` is `antigravity-cli` by default, else the `--app_data_dir` value (`antigravity-cli/brain/<id>` is then a symlink into it) |
//!
//! Note: OpenCode 1.1.x uses a multi-file format where session files only contain
//! metadata. Message content is stored in separate files under `storage/message/`
//! and `storage/part/`.
//!
//! # Trade-offs vs PTY Parsing
//!
//! **Pros:**
//! - Structured JSON data, agent has already done parsing
//! - More reliable than regex-based PTY parsing
//! - Access to internal agent state not visible in terminal output
//!
//! **Cons:**
//! - Buffering delays (file writes may be delayed)
//! - File location varies by agent and may change between versions
//! - Not all agents write session files in real-time
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::{SessionFileWatcher, create_watcher_for_path};
//! use ah_core::observed_events::AgentType;
//!
//! // Create a watcher based on the file path
//! let (watcher, agent_type) = create_watcher_for_path("/home/user/.claude/projects/-home-user-project/session.jsonl").await?;
//!
//! // Process events as they arrive
//! while let Some(event) = watcher.next_event().await {
//!     println!("Agent message: {}", event.content());
//! }
//! ```

pub mod agy;
pub mod claude_code;
pub mod codex;
pub mod copilot;
pub mod copilot_chat;
pub mod cursor;
pub mod discovery_report;
/// When native-session discovery runs its next pass.
pub mod discovery_wake;
pub mod gemini;
pub mod goose;
pub mod grok;
pub mod ignored;
pub mod minimax_code;
pub mod muse;
pub mod native_watch_hub;
pub mod one_shot;
#[cfg(test)]
mod one_shot_tests;
pub mod opencode;
pub mod opencode_index;
pub mod qwen;
pub mod recorder_ingest;
pub mod rendered;
pub mod session_attribution;
pub mod store_layout;
pub mod store_records;
pub mod tail_wake;
pub mod zcode;
pub mod zed;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use tokio::io::{AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::warn;

// Re-exports for convenience
pub use agy::{AntiGravityNoEventReason, AntiGravitySessionWatcher};
pub use claude_code::{ClaudeCodeSessionWatcher, ClaudeRecordsSeen, ClaudeReportedModel};
pub use codex::{CodexNoEventReason, CodexSessionWatcher};
pub use copilot::CopilotSessionWatcher;
pub use copilot_chat::CopilotChatSessionWatcher;
pub use cursor::CursorSessionWatcher;
pub use gemini::{
    GeminiNoEventReason, GeminiRecordReader, GeminiSessionWatcher, is_legacy_session_document,
    is_migrated_legacy_session_document, legacy_session_document_records,
};
pub use goose::GooseSessionWatcher;
pub use grok::GrokSessionWatcher;
pub use ignored::IgnoredRecordReason;
pub use minimax_code::{MinimaxCodeSessionWatcher, is_minimax_code_session_log};
pub use muse::{MuseRecordParser, MuseSessionWatcher};
pub use one_shot::{holds_recognized_records, read_complete_session_file};
pub use opencode::{OpenCodeSessionWatcher, OpenCodeSqliteSession, OpenCodeSqliteSessionRow};
pub use opencode_index::{
    OpenCodeIndexedSession, OpenCodeSessionCopy, OpenCodeSessionIndex, OpenCodeStoreFailure,
};
pub use qwen::QwenSessionWatcher;
pub use store_layout::{
    GrokSessionSummary, GrokTranscriptlessSession, NonSessionStoreFile,
    grok_sessions_without_transcript, non_session_store_file, read_grok_session_summary,
};
pub use tail_wake::{TailNudger, TailWake};
pub use zcode::{is_zcode_session_store, zcode_session_watcher, zcode_session_watcher_pinned};
pub use zed::ZedSessionWatcher;

/// Maximum time to wait for file events before timing out.
pub const DEFAULT_EVENT_TIMEOUT: Duration = Duration::from_millis(100);

/// Polling interval for file size checks when inotify is not available.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Reopen a session pathname when its size no longer matches the open file's
/// consumed offset.
///
/// Agent CLIs may create an empty placeholder and atomically replace it with a
/// populated JSONL file. An already-open descriptor then remains at EOF on the
/// old inode forever. Reopening at the last safe offset handles both that case
/// and ordinary truncation without replaying bytes that were already consumed.
///
/// A file that only **grew** is never reopened: the caller's EOF read and this
/// check are not atomic, so the agent can append in between, and the open
/// descriptor will simply read those bytes next. Reopening there was a data
/// loss, because the caller resets its line parser on a reopen and so dropped
/// the partial line it had buffered (the start of a record still being
/// written) while keeping the offset past it. The path is measured *before*
/// the descriptor: for one file that only grows, the descriptor's size is then
/// at least the path's, so a growth landing between the two measurements is
/// still seen as unread bytes on the open file and not as a replacement.
async fn reopen_session_file_if_size_changed(
    session_path: &Path,
    open: &File,
    current_offset: u64,
) -> std::io::Result<Option<(File, u64)>> {
    let path_len = tokio::fs::metadata(session_path).await?.len();
    if path_len == current_offset {
        return Ok(None);
    }
    if open.metadata().await?.len() > current_offset {
        return Ok(None);
    }

    let resume_offset = current_offset.min(path_len);
    let mut reopened = File::open(session_path).await?;
    reopened.seek(SeekFrom::Start(resume_offset)).await?;
    Ok(Some((reopened, resume_offset)))
}

/// Whether `part` is a record's first event, which is not serialized.
fn is_first_record_part(part: &u32) -> bool {
    *part == 0
}

/// Number the events one source record produced, in order
/// ([`SessionFileEvent::record_part`]).
pub(crate) fn number_record_parts(events: &mut [SessionFileEvent]) {
    for (part, event) in events.iter_mut().enumerate() {
        event.record_part = u32::try_from(part).unwrap_or(u32::MAX);
    }
}

/// An event parsed from an agent session file.
///
/// This struct represents a single entry that was read from the session file,
/// containing the parsed content and metadata about when and where it was read.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionFileEvent {
    /// Unique identifier for this event
    pub event_id: String,

    /// The type of session entry (message, tool_use, tool_result, etc.)
    pub entry_type: SessionEntryType,

    /// Raw JSON content of the entry (for debugging/logging)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_json: Option<String>,

    /// Byte offset in the file where this entry was read
    pub file_offset: u64,

    /// This event's place among the events its source record produced: 0
    /// for the first, and for a record that produces one event. A record can
    /// produce several (a Claude Code record with several content blocks, a
    /// Codex `local_shell_call` with its result, a Grok assistant entry with
    /// text and calls), and they all carry the record's `file_offset`, so
    /// `(file_offset, record_part)` names one event of a file across reads.
    #[serde(default, skip_serializing_if = "is_first_record_part")]
    pub record_part: u32,

    /// Timestamp when this event was detected
    pub detected_at: DateTime<Utc>,

    /// Agent type that produced this entry
    pub agent_type: AgentType,

    /// Sub-agent ID if this event originates from a sub-agent conversation.
    /// Set to the tool_use_id of the Task/dispatch call that spawned the sub-agent.
    /// Used to wrap these events in SubAgent SSE envelopes for the UI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_agent_id: Option<String>,
}

impl SessionFileEvent {
    /// Create a new session file event.
    pub fn new(
        event_id: String,
        entry_type: SessionEntryType,
        file_offset: u64,
        agent_type: AgentType,
    ) -> Self {
        Self {
            event_id,
            entry_type,
            raw_json: None,
            file_offset,
            record_part: 0,
            detected_at: Utc::now(),
            agent_type,
            sub_agent_id: None,
        }
    }

    /// Add raw JSON content for debugging.
    pub fn with_raw_json(mut self, raw_json: String) -> Self {
        self.raw_json = Some(raw_json);
        self
    }

    /// Mark this event as originating from a sub-agent conversation.
    pub fn with_sub_agent_id(mut self, sub_agent_id: String) -> Self {
        self.sub_agent_id = Some(sub_agent_id);
        self
    }

    /// Get the message content if this is an agent message.
    pub fn message_content(&self) -> Option<&str> {
        match &self.entry_type {
            SessionEntryType::AgentMessage { content, .. } => Some(content),
            _ => None,
        }
    }

    /// Check if this is a thinking/reasoning message.
    pub fn is_thinking(&self) -> bool {
        matches!(
            &self.entry_type,
            SessionEntryType::AgentMessage {
                is_thinking: true,
                ..
            }
        )
    }
}

/// Type of entry found in the session file.
///
/// Different agents have different entry formats, but they generally fall
/// into these categories.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEntryType {
    /// An agent message (text output to the user)
    AgentMessage {
        /// The message content
        content: String,
        /// Whether this is thinking/reasoning content
        is_thinking: bool,
    },

    /// A user message (input from the user)
    UserMessage {
        /// The message content
        content: String,
    },

    /// Tool/function use request
    ToolUse {
        /// Name of the tool being used
        tool_name: String,
        /// Tool call ID (if available)
        tool_id: Option<String>,
        /// Tool arguments as JSON
        args: serde_json::Value,
    },

    /// Tool/function result
    ToolResult {
        /// Tool call ID this result corresponds to
        tool_id: String,
        /// Result content
        content: String,
        /// Whether the tool execution resulted in an error
        is_error: bool,
    },

    /// Session metadata header
    SessionHeader {
        /// Session ID
        session_id: String,
        /// Working directory
        cwd: String,
        /// Additional metadata as JSON
        metadata: serde_json::Value,
    },

    /// Unknown or unparseable entry type
    Unknown {
        /// Description of what was found
        description: String,
    },
}

impl SessionEntryType {
    /// Convert a `SessionEntryType` to an [`ObservedEventKind`].
    ///
    /// Returns `None` for entry types that don't map to standalone observed events:
    /// - `ToolResult` entries complete a previous `ToolExecution` rather than creating
    ///   a new event
    /// - `Unknown` entries are not meaningful for the observed timeline
    ///
    /// For `ToolUse` entries, the resulting `ToolExecution` will have an empty result
    /// and zero duration; these should be completed later when the corresponding
    /// `ToolResult` arrives.
    pub fn to_observed_event_kind(&self) -> Option<ah_core::observed_events::ObservedEventKind> {
        use ah_core::observed_events::{ObservedEventKind, ToolResult as ObservedToolResult};

        match self {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => Some(ObservedEventKind::AgentMessage {
                content: content.clone(),
                is_thinking: *is_thinking,
            }),
            SessionEntryType::UserMessage { content } => Some(ObservedEventKind::UserMessage {
                content: content.clone(),
            }),
            SessionEntryType::ToolUse {
                tool_name, args, ..
            } => Some(ObservedEventKind::ToolExecution {
                tool_name: tool_name.clone(),
                args: args.clone(),
                result: ObservedToolResult::success(String::new()),
                duration_ms: 0,
            }),
            SessionEntryType::ToolResult { .. } => {
                // Tool results complete a previous ToolExecution - not a new event
                None
            }
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => Some(ObservedEventKind::SessionInfo {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
                metadata: metadata.clone(),
            }),
            SessionEntryType::Unknown { .. } => None,
        }
    }
}

/// Errors that can occur during session file watching.
#[derive(Debug, thiserror::Error)]
pub enum SessionWatcherError {
    /// File not found
    #[error("Session file not found: {0}")]
    FileNotFound(PathBuf),

    /// IO error during file operations
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON parsing error
    #[error("JSON parse error at offset {offset}: {message}")]
    JsonParse { offset: u64, message: String },

    /// Unsupported agent type
    #[error("Unsupported agent type for session watching: {0}")]
    UnsupportedAgent(String),

    /// Watcher was stopped
    #[error("Session watcher stopped")]
    Stopped,

    /// Channel closed
    #[error("Event channel closed")]
    ChannelClosed,

    /// Timeout waiting for events
    #[error("Timeout waiting for file events")]
    Timeout,
}

impl SessionWatcherError {
    /// The byte offset of the entry that failed to parse, for a parse error.
    pub fn offset(&self) -> Option<u64> {
        match self {
            Self::JsonParse { offset, .. } => Some(*offset),
            _ => None,
        }
    }
}

/// Result type for session watcher operations.
pub type SessionWatcherResult<T> = Result<T, SessionWatcherError>;

/// One session of a SQLite store that holds many (OpenCode `opencode.db`,
/// Goose `sessions.db`), as a reader that covers the whole store lists it
/// (`ah session-file audit`, `specs/Fleet-Session-Archive.md` §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteStoreSession {
    /// The session's id, to pin a watcher to.
    pub id: String,
    /// The working directory its row records, when it records one.
    pub cwd: Option<String>,
    /// How many messages the store holds for it. A session with none has
    /// nothing to convert.
    pub message_count: u64,
    /// The times the store records for it, in milliseconds since the Unix
    /// epoch, earliest first ([`recorded_time_span_ms`]): Goose's first and
    /// last message `created_timestamp` (stored in seconds), OpenCode's
    /// `time_created` and `time_updated`, the Cursor IDE composer's
    /// `lastUpdatedAt` (else `createdAt`). Empty when the store records none.
    /// The rows themselves are not the records a reader converts, so a
    /// reader that reports when a session happened (`ah session-file
    /// audit`'s provenance) takes them from here.
    pub recorded_times_ms: Vec<i64>,
}

/// The times a store records for one session, as
/// [`SqliteStoreSession::recorded_times_ms`] holds them: earliest first,
/// each once, without the unset ones (`None`, or at or before the Unix
/// epoch, which no session was written at).
pub fn recorded_time_span_ms(times: impl IntoIterator<Item = Option<i64>>) -> Vec<i64> {
    let mut times: Vec<i64> = times.into_iter().flatten().filter(|millis| *millis > 0).collect();
    times.sort_unstable();
    times.dedup();
    times
}

/// Counts the entries a line-oriented watcher could not parse.
///
/// A live watcher logs each failure as it happens (a corrupt line in a session
/// being recorded is worth a warning). A one-shot reader such as
/// `ah session-file inspect` sets [`EntryParseFailures::set_quiet`] instead and
/// reports the count once in its summary: a file that is mostly unparseable
/// would otherwise flood the terminal with one warning per line
/// (`specs/Native-Session-Migration.md` R2).
///
/// It also remembers the byte offsets of the failed entries (up to
/// [`EntryParseFailures::MAX_RECORDED_OFFSETS`]), so that a reader that
/// accounts for every record of a file, such as `ah session-file audit`
/// (`specs/Fleet-Session-Archive.md` §6), can tell which records the watcher
/// rejected without seeing the error text, which may quote the record.
#[derive(Debug, Default)]
pub struct EntryParseFailures {
    count: std::sync::atomic::AtomicU64,
    quiet: std::sync::atomic::AtomicBool,
    offsets: std::sync::Mutex<Vec<u64>>,
}

impl EntryParseFailures {
    /// A fresh counter that logs each failure.
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    /// Stop logging individual failures; they are still counted.
    pub fn set_quiet(&self, quiet: bool) {
        self.quiet.store(quiet, std::sync::atomic::Ordering::Relaxed);
    }

    /// How many failed-entry offsets are remembered. A file with more
    /// failures than this is still counted in full by [`Self::count`].
    pub const MAX_RECORDED_OFFSETS: usize = 100_000;

    /// Count one failure, and log it unless quiet.
    pub fn record(&self, watcher: &str, offset: Option<u64>, error: &dyn std::fmt::Display) {
        self.count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(offset) = offset {
            // A poisoned lock only means another recorder panicked mid-push;
            // the vector is still a valid list of offsets.
            let mut offsets = self.offsets.lock().unwrap_or_else(|poison| poison.into_inner());
            if offsets.len() < Self::MAX_RECORDED_OFFSETS {
                offsets.push(offset);
            }
        }
        let offset = offset.map(|offset| format!(" at offset {offset}")).unwrap_or_default();
        if self.quiet.load(std::sync::atomic::Ordering::Relaxed) {
            tracing::trace!("{watcher}: Error parsing entry{offset}: {error}");
        } else {
            warn!("{watcher}: Error parsing entry{offset}: {error}");
        }
    }

    /// Failures recorded so far.
    pub fn count(&self) -> u64 {
        self.count.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The byte offsets of the failed entries that carried one, in the order
    /// they failed (at most [`Self::MAX_RECORDED_OFFSETS`]).
    pub fn offsets(&self) -> Vec<u64> {
        self.offsets.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }
}

/// Where a watcher starts reading its session file
/// ([`SessionFileWatcher::start_at`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchStart {
    /// From the first byte: the entries already written are processed too.
    Beginning,
    /// From the end of the file when the watch starts.
    End,
    /// From this byte offset, which must be the start of a record: every byte
    /// before it is left unread. A recorder that resumes a native session
    /// follows its transcript from the length it had when the launch was
    /// prepared (`specs/AHR-Event-Fusion.md`, "Native Session Ownership
    /// Invariant"); an exact offset, not the end at some later moment, is what
    /// keeps the history out and every new turn in.
    Offset(u64),
}

/// Trait for session file watchers.
///
/// Each agent type has its own implementation that knows how to parse
/// its specific session file format.
#[async_trait]
pub trait SessionFileWatcher: Send + Sync {
    /// Get the agent type this watcher handles.
    fn agent_type(&self) -> AgentType;

    /// Get the path to the session file being watched.
    fn session_path(&self) -> &Path;

    /// Start watching the session file.
    ///
    /// This method should be called once to begin monitoring. It returns
    /// a receiver that will emit events as new entries are written to
    /// the session file.
    ///
    /// # Arguments
    ///
    /// * `start_from_end` - If true, only watch for new entries written after
    ///   this call. If false, also process existing entries in the file.
    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>>;

    /// Start watching the session file from `start`.
    ///
    /// [`WatchStart::Beginning`] and [`WatchStart::End`] are [`Self::start`].
    /// [`WatchStart::Offset`] is supported by the watchers of one append-only
    /// JSONL file whose [`Self::current_offset`] is a byte offset (Claude
    /// Code, Codex); the others refuse it with
    /// [`std::io::ErrorKind::Unsupported`] rather than read from elsewhere.
    async fn start_at(
        &mut self,
        start: WatchStart,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        match start {
            WatchStart::Beginning => self.start(false).await,
            WatchStart::End => self.start(true).await,
            WatchStart::Offset(offset) => Err(SessionWatcherError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                format!(
                    "the {:?} session watcher cannot start at byte offset {offset}",
                    self.agent_type()
                ),
            ))),
        }
    }

    /// Stop watching the session file.
    ///
    /// This method should be called to clean up resources when monitoring
    /// is no longer needed. Dropping a running watcher also ends its task
    /// ([`signal_watch_task_stop`]), but only `stop` followed by a drain of
    /// the channel ([`stop_and_drain`]) delivers what the watcher still holds.
    async fn stop(&mut self) -> SessionWatcherResult<()>;

    /// Check if the watcher is currently running.
    fn is_running(&self) -> bool;

    /// Get the current file offset (bytes read so far).
    fn current_offset(&self) -> u64;

    /// The counter of entries this watcher failed to parse, for watchers that
    /// parse line by line. `None` for watchers that do not count.
    fn entry_parse_failures(&self) -> Option<std::sync::Arc<EntryParseFailures>> {
        None
    }

    /// Whether the watcher has consumed everything the watched source
    /// currently holds.
    ///
    /// It includes the records the watcher holds back: a watcher whose causal
    /// gate holds a record is not caught up. A consumer that is about to stop
    /// the watcher waits on [`Self::has_read_to_end`] instead, and then drains
    /// the channel until it closes ([`stop_and_drain`]); waiting here would
    /// wait for the hold's wall clock.
    ///
    /// The default implementation is correct for every watcher whose
    /// [`Self::current_offset`] is a **byte** offset into a single append-only
    /// file (Claude Code, Codex, Gemini, Goose, Grok, Qwen): the watcher is
    /// caught up once it has read as many bytes as the file holds. A missing
    /// file counts as caught up — there is nothing left to consume — while a
    /// `metadata` failure we cannot classify counts as *not* caught up, so the
    /// caller keeps waiting rather than truncating the drain on a transient
    /// error.
    ///
    /// Watchers whose progress is not measured in bytes of `session_path()`
    /// **must** override this. Comparing a non-byte counter against a file
    /// length silently never becomes true, which turns a drain wait into a
    /// guaranteed full-timeout stall; see `OpenCodeSessionWatcher`, whose
    /// `current_offset` counts emitted events and whose watched path is a
    /// SQLite database.
    fn is_caught_up(&self) -> bool {
        byte_offset_reached_end(self.session_path(), self.current_offset())
    }

    /// Declare, before [`Self::start`], that the source is a complete file to
    /// be read once rather than a live one to be tailed.
    ///
    /// Reading a finished file must not depend on the wall clock: a watcher
    /// that bounds a wait by time because more input may still arrive (Claude
    /// Code's causal gate, [`ParentChainGate`]) waits for the end of the input
    /// instead, and the reader stops it there ([`read_complete_session_file`]).
    /// Watchers whose live behaviour is already right for a complete file keep
    /// the default, which does nothing. Live tailing never calls this.
    fn prepare_complete_read(&mut self) {}

    /// Set, before [`Self::start`], how the watcher waits at the end of its
    /// source for more to be written ([`TailWake`]). A recording that
    /// watches the source's directory nudges the watcher on each change
    /// instead of letting it poll. Watchers that do not tail one file by
    /// waiting at its end keep the default, which ignores the wake and goes
    /// on polling.
    fn set_tail_wake(&mut self, _wake: TailWake) {}

    /// Whether the watcher has read the whole source once: every byte (or
    /// row) the source held has gone through the parser, although records the
    /// watcher deliberately holds back may not have been forwarded yet.
    ///
    /// This, not [`Self::is_caught_up`], is what a consumer waits for before
    /// it stops the watcher: a one-shot read of a complete file, and a live
    /// consumer whose session has ended (the recorder, the in-VM replay).
    /// `is_caught_up` also waits for held records to be released, which at
    /// the end of a session means waiting for input that will never arrive,
    /// or for a wall-clock limit: a Claude Code record whose parent lives in
    /// another file, an OpenCode message that was never finished, a last line
    /// without a newline. Stopping at the end of input instead, and reading
    /// the channel until the watcher closes it ([`stop_and_drain`]), gets the
    /// held records out and stops waiting for the incomplete ones.
    ///
    /// The default is [`Self::is_caught_up`], which is the same thing for a
    /// watcher that holds nothing back. A watcher that holds records back
    /// must override this.
    fn has_read_to_end(&self) -> bool {
        self.is_caught_up()
    }
}

/// Stop `watcher` and collect, in order, every event it still yields on `rx`
/// (the receiver its [`SessionFileWatcher::start`] returned) until the watcher
/// closes the channel.
///
/// This is how every consumer ends a watch, one-shot or live. Stopping is what
/// releases the records a watcher holds back: Claude Code's causal gate
/// ([`ParentChainGate`]) drains whatever still waits for a parent (a sub-agent
/// transcript's first record, the root of a resumed, forked or compacted
/// session). Those records reach the channel only after `stop`, so a consumer
/// that stops reading at `stop` loses them. The channel closes once the
/// watcher's task has sent them and exited; every watcher's `stop` ends that
/// task, so the drain ends. A record the source never completed (a last line
/// without its newline, an OpenCode part still streaming) is not forwarded:
/// the consumer stops waiting for it rather than receiving it.
///
/// A live consumer stops a watcher once it has read its source to the end
/// ([`SessionFileWatcher::has_read_to_end`]) or its own deadline has passed.
/// It does not wait for time-bounded holds such as
/// [`CAUSAL_HOLD_LIMIT`] to expire: this drain is what delivers what they
/// hold, in order and without a race against their clock.
///
/// # Errors
///
/// The watcher's stop error. The channel is not drained then: a watcher that
/// failed to stop may never close it.
pub async fn stop_and_drain(
    watcher: &mut dyn SessionFileWatcher,
    rx: &mut mpsc::Receiver<SessionFileEvent>,
) -> SessionWatcherResult<Vec<SessionFileEvent>> {
    watcher.stop().await?;
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push(event);
    }
    Ok(events)
}

/// End a running watcher's background task when its handle is dropped.
///
/// Every watcher's `Drop` calls this with its `running` flag and the shutdown
/// sender that `start` stored. A watch task otherwise outlives a dropped
/// handle: it polls its source until it next fails to send an event, which
/// for a source that stops growing is never. Callers that drop watchers
/// without stopping them (an aborted forwarding task, a consumer that stops
/// reading) would leak one polling task per watcher.
///
/// Only the handle `start` was called on holds the sender, so the internal
/// handles a watch loop builds for itself, and a handle already stopped, do
/// nothing here. Setting `running` is what every watch loop checks on each
/// pass; the shutdown signal is sent too where the channel has room, for the
/// loops that look only at it. `Drop` cannot await, so unlike
/// [`SessionFileWatcher::stop`] this does not wait for the signal to be
/// accepted.
pub(crate) fn signal_watch_task_stop(
    running: &std::sync::atomic::AtomicBool,
    shutdown_tx: &mut Option<mpsc::Sender<()>>,
) {
    if let Some(tx) = shutdown_tx.take() {
        running.store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = tx.try_send(());
    }
}

/// Whether a watcher that has consumed `offset` bytes of `path` has reached
/// its end: the rule behind [`SessionFileWatcher::is_caught_up`] for a watcher
/// whose offset is a byte offset into a single append-only file.
///
/// A missing file counts as consumed: there is nothing left in it. A
/// `metadata` failure that cannot be classified counts as not consumed, so a
/// caller keeps waiting rather than truncating a read on a transient error.
pub(crate) fn byte_offset_reached_end(path: &Path, offset: u64) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => offset >= metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// How long a record may wait for a parent that never arrives before the gate
/// gives up and releases it in file order.
///
/// Five seconds matches the recorder's fusion correlation timeout
/// (`ah-tui` `record.rs`, `EventFusionConfig::correlation_timeout`), so a
/// record released mid-session can still be correlated. The limit only
/// matters while the session runs: when a consumer ends the watch it stops
/// the watcher, which releases whatever is still held at once, and drains the
/// channel until it closes ([`stop_and_drain`]). No consumer relies on this
/// clock expiring before its own deadline.
pub const CAUSAL_HOLD_LIMIT: Duration = Duration::from_secs(5);

/// Restores the CAUSAL order of a `parentUuid`-threaded session file.
///
/// # Why this exists
///
/// Claude Code's JSONL transcript is a linked list: every record carries a
/// `uuid`, and `parentUuid` names the record it follows. The CLI normally
/// appends in that order, and `AHR-Event-Fusion` requires the watcher to
/// preserve "the session's original event order".
///
/// Under load it does not. Claude Code 2.1.272 writes a turn as two batches —
/// the pre-response batch (the `user` record and its attachments) and the
/// post-response batch (the `assistant` record, its prompt snapshot and the
/// turn-duration record) — and the second batch can reach the file FIRST, in
/// full. A watcher that forwards in file order then publishes the agent's
/// answer before the question that caused it, and every downstream consumer
/// (fusion buffer, AHR, REST projection) inherits that inversion, because each
/// stamps its own detection time rather than reading the thread.
///
/// The `parentUuid` chain is intact in that case, so the original order is
/// recoverable: hold a record whose parent has not been seen, and release it
/// the moment the parent arrives.
///
/// # Contract
///
/// - A record with no `uuid`, a null/absent parent, or an **already-seen**
///   parent passes through immediately. Releasing it then releases every
///   descendant waiting on it, recursively, in file-offset order.
/// - Anything else is held, keyed by file offset.
/// - The unit is the RECORD, not the event. A record can produce several
///   events (a Claude Code record with several content blocks), and the gate
///   holds and releases them together, in the order the record gave them,
///   before anything that hangs from the record. Released one by one, a
///   record's descendants would overtake its own later blocks, and two
///   held events at one file offset would collide.
/// - `seen` records EVERY `uuid`, including attachment and system records that
///   are never projected downstream: the chain runs THROUGH them (the
///   assistant's parent is a `prompt_snapshot` attachment), so skipping them
///   would strand its children forever.
/// - [`Self::release_expired`] bounds the wait. A record whose parent never
///   arrives — a resume or fork whose parent lives in another file, or a
///   compaction root — is released in file order after [`CAUSAL_HOLD_LIMIT`].
/// - Timestamps are re-stamped on release so a downstream consumer that reads
///   `detected_at` never sees time run backwards.
/// - For a one-shot read of a complete file ([`Self::for_complete_file`]) the
///   gate knows every `uuid` the file holds. A record whose parent is not
///   among them is a root, and passes at once, in file order; a record whose
///   parent comes later in the file waits for it, however long reading takes.
///   No wait is bounded by time, so the order of a complete read does not
///   depend on how fast the host is.
///
/// The gate is pure and clock-injected: callers pass `now`, so tests do not
/// sleep. It lives here rather than in the Claude watcher because Qwen's
/// transcript uses the same threading and can adopt it unchanged.
#[derive(Debug, Default)]
pub struct ParentChainGate {
    /// Every `uuid` released so far.
    seen: HashSet<String>,
    /// Records waiting for a parent, keyed by file offset (= file order).
    held: BTreeMap<u64, HeldRecord>,
    /// Which held offsets are waiting on each missing parent `uuid`.
    waiting_on: HashMap<String, Vec<u64>>,
    /// The `detected_at` of the most recently released event, so re-stamping
    /// can keep the stream monotonic.
    last_emitted: Option<DateTime<Utc>>,
    /// For a complete file: every `uuid` it holds. A parent outside this set
    /// will never arrive, so a record pointing at it is not held.
    file_uuids: Option<HashSet<String>>,
}

#[derive(Debug)]
struct HeldRecord {
    /// The record's events, in the order the record produced them.
    events: Vec<SessionFileEvent>,
    uuid: Option<String>,
    parent: String,
    held_since: Instant,
}

impl ParentChainGate {
    /// A gate that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// A gate for a one-shot read of a complete file whose records carry
    /// `file_uuids`.
    ///
    /// A record whose parent is not in `file_uuids` (the first record of a
    /// sub-agent transcript, whose parent is in the parent session's file; a
    /// resumed, forked or compacted session's root) passes at once instead of
    /// waiting for [`CAUSAL_HOLD_LIMIT`]: the file is complete, so that parent
    /// will never arrive. A record whose parent IS in the file still waits for
    /// it, so an inverted batch is put back in causal order. The caller does
    /// not call [`Self::release_expired`]; [`Self::drain`] at the end of the
    /// input releases whatever a malformed chain (a cycle) still holds.
    pub fn for_complete_file(file_uuids: HashSet<String>) -> Self {
        Self {
            file_uuids: Some(file_uuids),
            ..Self::default()
        }
    }

    /// Record a `uuid` as seen WITHOUT emitting anything.
    ///
    /// Used to seed the prefix a `start_from_end` watcher skipped: those
    /// records were never forwarded, but their uuids are the parents the first
    /// forwarded records point at, and without them the gate would hold the
    /// whole tail until the limit expired.
    pub fn mark_seen(&mut self, uuid: impl Into<String>) {
        self.seen.insert(uuid.into());
    }

    /// Offer a parsed record that produced exactly one event to the gate; see
    /// [`Self::admit_record`].
    pub fn admit(
        &mut self,
        event: SessionFileEvent,
        uuid: Option<String>,
        parent: Option<String>,
        now: Instant,
    ) -> Vec<SessionFileEvent> {
        let offset = event.file_offset;
        self.admit_record(offset, vec![event], uuid, parent, now)
    }

    /// Offer one parsed record, read at file offset `offset`, to the gate,
    /// with every event it produced, in order (none, for a record that only
    /// threads the chain).
    ///
    /// Returns the events that are now releasable, in causal order: the
    /// record's own events when its parent is known, followed by those of
    /// any descendants that were waiting on it; or nothing when the record
    /// must wait.
    pub fn admit_record(
        &mut self,
        offset: u64,
        events: Vec<SessionFileEvent>,
        uuid: Option<String>,
        parent: Option<String>,
        now: Instant,
    ) -> Vec<SessionFileEvent> {
        let blocked = match (&uuid, &parent) {
            // A record with no identity of its own cannot be a link in the
            // chain, so nothing can be waiting on it and nothing is gained by
            // holding it.
            (None, _) => None,
            (Some(_), None) => None,
            (Some(_), Some(parent)) if self.seen.contains(parent) => None,
            // A complete file that does not hold the parent never will.
            (Some(_), Some(parent))
                if self
                    .file_uuids
                    .as_ref()
                    .is_some_and(|file_uuids| !file_uuids.contains(parent)) =>
            {
                None
            }
            (Some(_), Some(parent)) => Some(parent.clone()),
        };

        if let Some(parent) = blocked {
            self.waiting_on.entry(parent.clone()).or_default().push(offset);
            self.held.insert(
                offset,
                HeldRecord {
                    events,
                    uuid,
                    parent,
                    held_since: now,
                },
            );
            return Vec::new();
        }

        let mut released = Vec::new();
        self.release(events, uuid, &mut released);
        released
    }

    /// Release everything held longer than [`CAUSAL_HOLD_LIMIT`], oldest file
    /// offset first, together with anything that then becomes releasable.
    ///
    /// Call this on every poll tick, including ticks that read no bytes:
    /// without it a record whose parent is in ANOTHER file (a resumed or forked
    /// session) would be held forever.
    pub fn release_expired(&mut self, now: Instant) -> Vec<SessionFileEvent> {
        let expired = self
            .held
            .iter()
            .filter(|(_, record)| now.duration_since(record.held_since) >= CAUSAL_HOLD_LIMIT)
            .map(|(offset, _)| *offset)
            .collect::<Vec<_>>();
        self.force_release(&expired)
    }

    /// Release everything still held, in file order. Called when the watcher is
    /// shutting down, so a held record is never silently dropped.
    pub fn drain(&mut self) -> Vec<SessionFileEvent> {
        let all = self.held.keys().copied().collect::<Vec<_>>();
        self.force_release(&all)
    }

    /// How many records are currently waiting for a parent.
    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    fn force_release(&mut self, offsets: &[u64]) -> Vec<SessionFileEvent> {
        let mut released = Vec::new();
        for offset in offsets {
            let Some(record) = self.take_held(*offset) else {
                continue;
            };
            warn!(
                uuid = record.uuid.as_deref().unwrap_or("<none>"),
                missing_parent = %record.parent,
                file_offset = offset,
                "session transcript record released without its parent; causal order for this \
                 record is the file's own order"
            );
            self.release(record.events, record.uuid, &mut released);
        }
        released
    }

    /// Emit a record's `events`, in order, then everything that was waiting
    /// on its `uuid`, and so on down the chain, depth first in file-offset
    /// order.
    ///
    /// The traversal uses an explicit stack rather than recursion: the depth is
    /// the length of the longest HELD chain, which is agent-controlled, and a
    /// recursive walk would turn a pathologically reverse-threaded transcript
    /// into a stack overflow inside the recorder's watcher task.
    fn release(
        &mut self,
        events: Vec<SessionFileEvent>,
        uuid: Option<String>,
        out: &mut Vec<SessionFileEvent>,
    ) {
        let mut pending = vec![(events, uuid)];
        while let Some((events, uuid)) = pending.pop() {
            for event in events {
                self.emit(event, out);
            }
            let Some(uuid) = uuid else {
                continue;
            };
            self.seen.insert(uuid.clone());
            let Some(mut children) = self.waiting_on.remove(&uuid) else {
                continue;
            };
            children.sort_unstable();
            // Reversed, because the stack pops last-in first: the lowest
            // offset must come out first, and a child's own descendants must
            // precede the next sibling.
            for offset in children.into_iter().rev() {
                let Some(record) = self.held.remove(&offset) else {
                    continue;
                };
                pending.push((record.events, record.uuid));
            }
        }
    }

    /// Hand one event to the output, re-stamped so a reordered release never
    /// moves a downstream timestamp backwards; the AHR payload and the REST
    /// projection both read `detected_at`.
    fn emit(&mut self, mut event: SessionFileEvent, out: &mut Vec<SessionFileEvent>) {
        if let Some(last) = self.last_emitted {
            if event.detected_at < last {
                event.detected_at = last;
            }
        }
        self.last_emitted = Some(event.detected_at);
        out.push(event);
    }

    /// Remove one held record, keeping `waiting_on` consistent.
    fn take_held(&mut self, offset: u64) -> Option<HeldRecord> {
        let record = self.held.remove(&offset)?;
        if let Some(siblings) = self.waiting_on.get_mut(&record.parent) {
            siblings.retain(|held| *held != offset);
            if siblings.is_empty() {
                self.waiting_on.remove(&record.parent);
            }
        }
        Some(record)
    }
}

/// Whether `path_str` (with `/` separators) is a session file in an OpenCode
/// data directory, wherever that directory is.
///
/// OpenCode's data directory is `$XDG_DATA_HOME/opencode` on every platform
/// (`~/.local/share/opencode` by default, `%LOCALAPPDATA%\opencode` on a
/// Windows host that sets `XDG_DATA_HOME` to `%LOCALAPPDATA%`; see
/// `ah_core::agent_paths`), so its location is arbitrary and only its name
/// and inner layout identify it. Accepted, under a directory named exactly
/// `opencode`:
///
/// - `opencode.db`, or `opencode-<channel>.db` of another release channel's
///   builds (the SQLite store of OpenCode >= 1.2;
///   [`opencode_index::is_opencode_sqlite_store_name`]);
/// - `storage/session/<projectID>/ses_*.json` (OpenCode 1.1.x);
/// - `sessions/<session-id>.json` (older OpenCode).
fn is_opencode_store_path(path_str: &str) -> bool {
    let data_dir = format!("/{}/", ah_core::agent_paths::OPENCODE_APP_DIR_NAME);
    // A leading `/` lets a relative path that starts at the data directory
    // match as well.
    let rooted = if path_str.starts_with('/') {
        std::borrow::Cow::Borrowed(path_str)
    } else {
        std::borrow::Cow::Owned(format!("/{path_str}"))
    };
    let Some((before_name, file_name)) = rooted.rsplit_once('/') else {
        return false;
    };
    if opencode_index::is_opencode_sqlite_store_name(file_name) {
        return format!("{before_name}/").ends_with(&data_dir);
    }
    file_name.ends_with(".json")
        && [
            format!("{data_dir}storage/session/"),
            format!("{data_dir}sessions/"),
        ]
        .iter()
        .any(|layout| rooted.contains(layout.as_str()))
}

/// Infer the agent type from a session file path.
///
/// This function examines the file path to determine which agent created
/// the session file based on known path patterns.
///
/// # Arguments
///
/// * `path` - Path to the session file
///
/// # Returns
///
/// The inferred agent type, or `Unknown` if the path doesn't match any known pattern.
///
/// # Examples
///
/// ```rust
/// use ah_agents::session_watchers::infer_agent_type_from_path;
/// use ah_core::observed_events::AgentType;
/// use std::path::Path;
///
/// // Claude Code session file
/// let path = Path::new("/home/user/.claude/projects/-home-user-code/session.jsonl");
/// assert_eq!(infer_agent_type_from_path(path), AgentType::ClaudeCode);
///
/// // Codex session file
/// let path = Path::new("/home/user/.codex/sessions/2025/01/15/session.rollout.jsonl");
/// assert_eq!(infer_agent_type_from_path(path), AgentType::Codex);
///
/// // Goose session file
/// let path = Path::new("/home/user/.local/share/goose/sessions/sessions.db");
/// assert_eq!(infer_agent_type_from_path(path), AgentType::Goose);
/// ```
pub fn infer_agent_type_from_path(path: &Path) -> AgentType {
    // Normalize backslashes to forward slashes for substring matching. Every
    // agent-directory pattern below is expressed with `/` because the on-disk
    // conventions are defined that way in the agents' own docs — matching the
    // native `path.to_string_lossy()` on Windows (which yields `\` separators)
    // would spuriously miss valid session files.
    let raw = path.to_string_lossy();
    let path_str: std::borrow::Cow<'_, str> = if raw.contains('\\') {
        std::borrow::Cow::Owned(raw.replace('\\', "/"))
    } else {
        raw
    };

    // `COPILOT_HOME` may be any directory, so classify the schema-backed tail
    // rather than assuming a literal `.copilot` ancestor.
    if copilot::copilot_session_id_from_path(path).is_some() {
        return AgentType::Copilot;
    }

    // Claude Code: ~/.claude/projects/<encoded-path>/<session-id>.jsonl, and
    // sub-agent transcripts below it, but not the workflow tool's journal
    // (`store_layout::NonSessionStoreFile::ClaudeWorkflowJournal`).
    if path_str.contains(".claude/projects/")
        && path_str.ends_with(".jsonl")
        && non_session_store_file(path).is_none()
    {
        return AgentType::ClaudeCode;
    }

    // Codex rollout files under ~/.codex/sessions/YYYY/MM/DD/:
    //   - codex 0.128: `rollout-<timestamp>-<uuid>.jsonl`
    //   - older builds: `<session-id>.rollout.jsonl`
    if path_str.contains(".codex/sessions/")
        && (path_str.ends_with(".rollout.jsonl")
            || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl")))
    {
        return AgentType::Codex;
    }

    // Goose's current shared SQLite store and legacy per-session files, whose
    // directory is platform-specific:
    //   unix:    ~/.local/share/goose/sessions/{sessions.db,*.jsonl}
    //   Windows: %APPDATA%\Block\goose\data\sessions\{sessions.db,*.jsonl}
    // Classification runs on paths that may have been produced on ANOTHER
    // platform (e.g. inspecting a captured session tree), so accept both
    // layouts regardless of the host. See `ah_core::agent_paths` for goose's
    // own `etcetera` resolution.
    let file_name = path.file_name().and_then(|name| name.to_str());
    let is_goose_session_file = file_name.is_some_and(|name| {
        name == ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE || name.ends_with(".jsonl")
    });
    let is_platform_goose_layout = [
        ah_core::agent_paths::GOOSE_POSIX_DATA_DIR_SUFFIX,
        ah_core::agent_paths::GOOSE_WINDOWS_DATA_DIR_SUFFIX,
    ]
    .iter()
    .any(|data_dir| path_str.contains(&format!("{data_dir}/sessions/")));
    // With an explicit GOOSE_PATH_ROOT, Goose uses
    // `<arbitrary-root>/data/sessions/sessions.db`. The arbitrary prefix makes
    // suffix classification impossible, so recognize only the exact database
    // filename and exact `data/sessions` leaves. Do not broaden legacy JSONL or
    // arbitrary `.db` inference.
    let is_explicit_path_root_database = file_name
        == Some(ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE)
        && path.parent().and_then(Path::file_name).and_then(|name| name.to_str())
            == Some("sessions")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            == Some("data");
    if is_goose_session_file && (is_platform_goose_layout || is_explicit_path_root_database) {
        return AgentType::Goose;
    }

    // OpenCode: its SQLite stores (`opencode.db`, or `opencode-<channel>.db`
    // for a build of another release channel; see
    // `opencode_index::is_opencode_sqlite_store_name`) and session JSON files
    // under any data directory named `opencode` (`~/.local/share/opencode`,
    // `$XDG_DATA_HOME/opencode`, `%LOCALAPPDATA%\opencode`).
    if is_opencode_store_path(&path_str) {
        return AgentType::OpenCode;
    }

    // Grok Build: ~/.grok/sessions/<encoded-cwd>/<session-uuid>/chat_history.jsonl
    if path_str.contains(".grok/sessions/") && path_str.ends_with("chat_history.jsonl") {
        return AgentType::Grok;
    }

    // ZCode: <data root>/.zcode/cli/db/db.sqlite (one store for every session).
    if zcode::is_zcode_session_store(&path_str) {
        return AgentType::Zcode;
    }

    // MiniMax Code: <data-dir>/v2/sessions/<YYYY>/<MM>/<DD>/<time>-session_<b64>/messages.jsonl
    if minimax_code::is_minimax_code_session_log(&path_str) {
        return AgentType::MinimaxCode;
    }

    // Muse Code: $XDG_DATA_HOME/muse/sessions/<YYYY>/<MM>/<DD>/<uuid>/session.jsonl
    // (and a child session's log below its parent's `subagent/<uuid>/`).
    if muse::is_muse_session_log(&path_str) {
        return AgentType::Muse;
    }

    // Gemini CLI auto-session: ~/.gemini/tmp/<projId>/chats/session-<ts>-<id>.jsonl
    if path_str.contains(".gemini/tmp/")
        && path_str.contains("/chats/")
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("session-") && name.ends_with(".jsonl"))
    {
        return AgentType::Gemini;
    }

    // Qwen Code auto-session (a Gemini CLI fork that DIVERGED from gemini's
    // scheme): ~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl, where
    // the filename is a UUID (`SESSION_FILE_PATTERN = /^[0-9a-fA-F-]{32,36}\.jsonl$/`).
    if path_str.contains(".qwen/projects/")
        && path_str.contains("/chats/")
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".jsonl"))
    {
        return AgentType::Qwen;
    }

    // AntiGravity CLI: each conversation has two transcripts,
    //   <data-root>/brain/<conversation-id>/.system_generated/logs/transcript_full.jsonl (complete)
    //   <data-root>/brain/<conversation-id>/.system_generated/logs/transcript.jsonl      (lossy)
    // where <data-root> is ~/.gemini/antigravity-cli by default and
    // ~/.gemini/<value> under `--app_data_dir=<value>` (with
    // antigravity-cli/brain/<id> then a symlink into it). Match on the
    // structural tail rather than the root name, which is free-form, and keep
    // accepting the historical `antigravity-cli/brain/…/transcript{,_full}.jsonl`
    // shape. (`agy` stores nothing under ~/.antigravity — see
    // docs/research/AntiGravity-Session-File-Format.md.)
    // A conversation with no transcript is read from its trajectory store,
    // <data-root>/conversations/<conversation-id>.db (or the IDE's sealed
    // .pb).
    if crate::agy_session::source::is_agy_store_path(path) {
        return AgentType::AntiGravity;
    }

    // Cursor: the CLI's per-conversation store
    // (`chats/<md5(cwd)>/<id>/store.db`), its agent transcripts
    // (`agent-transcripts/<id>/<id>.jsonl`, `…/<parent>/subagents/<id>.jsonl`)
    // and the IDE's `Cursor/User/globalStorage/state.vscdb`
    // (`crate::cursor_session::paths`).
    if crate::cursor_session::CursorSourceKind::of_path(path).is_some() {
        return AgentType::Cursor;
    }

    // VS Code Copilot Chat: `workspaceStorage/<window>/chatSessions/<id>.json[l]`
    // and the global `emptyWindowChatSessions/` and `transferredChatSessions/`
    // (`crate::copilot_chat_session::paths`).
    if crate::copilot_chat_session::CopilotChatSourceKind::of_path(path).is_some() {
        return AgentType::CopilotChat;
    }

    // Windsurf: a Cascade trajectory, `.codeium/windsurf*/cascade/<uuid>.pb`
    // (`crate::windsurf_session`).
    if crate::windsurf_session::is_cascade_path(path) {
        return AgentType::Windsurf;
    }

    // Zed: `threads/threads.db`, the legacy `threads/threads-db.<n>.mdb/data.mdb`
    // and `conversations/*.zed.json` (`crate::zed_session`).
    if crate::zed_session::ZedStoreFile::of_path(path).is_some_and(|kind| kind.is_session_source())
    {
        return AgentType::Zed;
    }
    if crate::agy_session::source::is_agy_transcript_path(path)
        || (path_str.contains("antigravity-cli/brain/")
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(crate::agy_session::source::is_transcript_file_name))
    {
        return AgentType::AntiGravity;
    }

    AgentType::Unknown("unknown".to_string())
}

/// Create a session file watcher for the given path.
///
/// This function automatically infers the agent type from the path and
/// creates the appropriate watcher implementation.
///
/// # Arguments
///
/// * `path` - Path to the session file to watch
///
/// # Returns
///
/// A tuple of (watcher, agent_type), or an error if the agent type is unsupported.
pub async fn create_watcher_for_path(
    path: impl AsRef<Path>,
) -> SessionWatcherResult<(Box<dyn SessionFileWatcher>, AgentType)> {
    let path = path.as_ref();
    let agent_type = infer_agent_type_from_path(path);

    let watcher: Box<dyn SessionFileWatcher> = match &agent_type {
        AgentType::ClaudeCode => Box::new(ClaudeCodeSessionWatcher::new(path.to_path_buf())),
        AgentType::Codex => Box::new(CodexSessionWatcher::new(path.to_path_buf())),
        AgentType::Goose => Box::new(GooseSessionWatcher::new(path.to_path_buf())),
        AgentType::OpenCode => Box::new(OpenCodeSessionWatcher::new(path.to_path_buf())),
        AgentType::Grok => Box::new(GrokSessionWatcher::new(path.to_path_buf())),
        AgentType::Muse => Box::new(MuseSessionWatcher::new(path.to_path_buf())),
        AgentType::MinimaxCode => Box::new(MinimaxCodeSessionWatcher::new(path.to_path_buf())),
        AgentType::Zcode => Box::new(zcode_session_watcher(path.to_path_buf())),
        AgentType::Gemini => Box::new(GeminiSessionWatcher::new(path.to_path_buf())),
        AgentType::Qwen => Box::new(QwenSessionWatcher::new(path.to_path_buf())),
        AgentType::Copilot => Box::new(CopilotSessionWatcher::new(path.to_path_buf())),
        AgentType::AntiGravity => Box::new(AntiGravitySessionWatcher::new(path.to_path_buf())),
        AgentType::Cursor => Box::new(CursorSessionWatcher::new(path.to_path_buf())),
        AgentType::CopilotChat => Box::new(CopilotChatSessionWatcher::new(path.to_path_buf())),
        AgentType::Windsurf => {
            Box::new(AntiGravitySessionWatcher::for_windsurf(path.to_path_buf()))
        }
        AgentType::Zed => Box::new(ZedSessionWatcher::new(path.to_path_buf())),
        AgentType::Unknown(name) => {
            return Err(SessionWatcherError::UnsupportedAgent(name.clone()));
        }
        other => {
            return Err(SessionWatcherError::UnsupportedAgent(
                other.display_name().to_string(),
            ));
        }
    };

    Ok((watcher, agent_type))
}

/// U+FEFF, the byte order mark, which a UTF-8 file may start with: three
/// bytes, `EF BB BF`. Windows PowerShell 5.1 writes one when a session file
/// is rewritten with `Out-File` or `Set-Content -Encoding UTF8`
/// (<https://learn.microsoft.com/powershell/module/microsoft.powershell.core/about/about_character_encoding>);
/// RFC 8259 §8.1 (<https://www.rfc-editor.org/rfc/rfc8259#section-8.1>)
/// lets a JSON parser ignore it, and `serde_json` does not. `str::trim`
/// keeps it too: it is not white space.
pub const UTF8_BOM: char = '\u{feff}';

/// `text`, the start of a file, without one leading [`UTF8_BOM`].
pub fn strip_leading_bom(text: &str) -> &str {
    text.strip_prefix(UTF8_BOM).unwrap_or(text)
}

/// The text of the JSONL record on `line`, a line that starts at byte
/// `line_offset` of its file: the line trimmed, and for the file's first
/// line (offset 0) without one leading [`UTF8_BOM`]. The converters
/// ([`IncrementalJsonlParser`]), `ah session-file`'s input sniff and the
/// audit's record scan take a session file's records through this, so a
/// record's text (its `raw_json`, and the audit's line hash) is the same
/// whoever reads it. A reader that reads a whole file as text strips the
/// BOM with [`strip_leading_bom`] instead.
///
/// The BOM's bytes still count toward the offsets of the lines that follow:
/// offsets are positions in the file. A BOM anywhere else is the record's
/// own text and leaves it unparseable, as it is.
pub fn jsonl_record_text(line: &str, line_offset: u64) -> &str {
    let line = if line_offset == 0 {
        strip_leading_bom(line)
    } else {
        line
    };
    line.trim()
}

/// Incremental JSONL parser for append-only session files.
///
/// This struct handles the incremental parsing of JSONL files where new
/// lines are appended over time. It tracks the current file position and
/// only parses newly added content.
#[derive(Debug)]
pub struct IncrementalJsonlParser {
    /// Current byte offset in the file
    offset: u64,
    /// Raw bytes for an incomplete line (partial JSON that spans reads).
    ///
    /// Keeping this buffer as bytes is important because an append/read
    /// boundary may fall inside a multi-byte UTF-8 code point. Decoding only
    /// after the terminating newline arrives preserves the original text.
    line_buffer: Vec<u8>,
    /// Bytes the newline search has examined so far, so that a test can bound
    /// the framing's work by the input's size.
    #[cfg(test)]
    newline_scan_bytes: u64,
}

impl IncrementalJsonlParser {
    /// Create a new incremental parser starting at the given offset.
    pub fn new(start_offset: u64) -> Self {
        Self {
            offset: start_offset,
            line_buffer: Vec::new(),
            #[cfg(test)]
            newline_scan_bytes: 0,
        }
    }

    /// Bytes the newline search has examined since the parser was created.
    #[cfg(test)]
    pub(crate) fn newline_scan_bytes(&self) -> u64 {
        self.newline_scan_bytes
    }

    /// Get the current file offset.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Parse new content and extract complete JSON lines.
    ///
    /// This method handles partial lines that may span multiple reads.
    /// It returns an iterator over (line_start_offset, json_string) pairs.
    ///
    /// # Arguments
    ///
    /// * `content` - New content to parse (bytes read from the file)
    ///
    /// # Returns
    ///
    /// An iterator of (offset, json_string) pairs for each complete line.
    pub fn parse_new_content(&mut self, content: &[u8]) -> Vec<(u64, String)> {
        let mut results = Vec::new();
        let buffered_start = self.offset.saturating_sub(self.line_buffer.len() as u64);
        // The buffered partial line holds no newline: every call consumes the
        // buffer up to its last one. So only the new bytes are searched.
        // Searching the whole partial line again on every read made a record
        // that arrives over `k` reads cost `k²/2` reads' worth of scanning: a
        // Codex `item_completed` record of 2.4 MB, read 8 KiB at a time,
        // scanned 350 MB, and one 467 MB rollout of such records 6.4 GB,
        // enough to exceed the import audit's per-file limit.
        let mut search_from = self.line_buffer.len();
        self.line_buffer.extend_from_slice(content);

        // A newline terminates the entire JSON record, so decoding here cannot
        // mistake a valid UTF-8 prefix for malformed input merely because a
        // previous file read ended in the middle of a code point.
        let mut consumed = 0;
        while let Some(newline) = self.find_newline(search_from) {
            let line_offset = buffered_start + consumed as u64;
            let line = String::from_utf8_lossy(&self.line_buffer[consumed..newline]);
            let trimmed = jsonl_record_text(&line, line_offset);
            if !trimmed.is_empty() {
                results.push((line_offset, trimmed.to_string()));
            }
            consumed = newline + 1;
            search_from = consumed;
        }

        if consumed > 0 {
            self.line_buffer.drain(..consumed);
        }

        // Update offset to end of parsed content
        self.offset += content.len() as u64;

        results
    }

    /// The index of the first newline in the buffer at or after `from`.
    fn find_newline(&mut self, from: usize) -> Option<usize> {
        let found = self.line_buffer[from..].iter().position(|byte| *byte == b'\n');
        #[cfg(test)]
        {
            self.newline_scan_bytes +=
                found.map_or(self.line_buffer.len() - from, |position| position + 1) as u64;
        }
        found.map(|position| from + position)
    }

    /// Clear the parser state and reset to a new offset.
    pub fn reset(&mut self, new_offset: u64) {
        self.offset = new_offset;
        self.line_buffer.clear();
    }

    /// Check if there's a partial line buffered.
    pub fn has_partial_line(&self) -> bool {
        !self.line_buffer.is_empty()
    }

    /// The offset just past the last complete line: [`Self::offset`] less the
    /// buffered partial line. A reader whose progress marker must not count
    /// bytes it has not turned into records yet reports this one.
    pub fn complete_offset(&self) -> u64 {
        self.offset.saturating_sub(self.line_buffer.len() as u64)
    }

    /// Take the buffered partial line, with its offset, when it is already a
    /// complete JSON value: the last record of a file written whole without a
    /// trailing newline (Cursor's agent transcripts are, `crate::cursor_session`).
    ///
    /// A JSON value that parses cannot grow into another record without a
    /// newline first, so taking it never splits a record a writer is still
    /// appending; the newline that may follow it later yields an empty line,
    /// which [`Self::parse_new_content`] skips. A partial line that does not
    /// parse (a record still being written) stays buffered.
    pub fn take_complete_partial_line(&mut self) -> Option<(u64, String)> {
        let start = self.offset.saturating_sub(self.line_buffer.len() as u64);
        let line = String::from_utf8_lossy(&self.line_buffer);
        let trimmed = jsonl_record_text(&line, start);
        if trimmed.is_empty() || serde_json::from_str::<serde_json::Value>(trimmed).is_err() {
            return None;
        }
        let record = trimmed.to_string();
        self.line_buffer.clear();
        Some((start, record))
    }
}

/// Content hash for deduplication with PTY-detected messages.
///
/// This function generates a simple hash of message content that can be
/// used to deduplicate messages detected from both session files and PTY
/// output.
pub fn content_hash(content: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    // Normalize whitespace for comparison
    let normalized: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    normalized.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session file that merely grew between a watcher's EOF read and its
    /// size check is not reopened. Reopening resets the line parser, so the
    /// partial line it had buffered (the first half of a record the agent
    /// was still writing) was dropped while the offset stayed past it: the
    /// record's second half was then parsed alone and the record was lost.
    /// That is the race behind the occasional
    /// `c2_live_watcher_converts_a_partly_written_multi_block_record_once_whole`
    /// failure; this pins the decision itself, without the timing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_file_that_grew_after_the_eof_read_is_not_reopened() {
        use tokio::io::AsyncReadExt as _;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("growing.jsonl");
        std::fs::write(&path, b"{\"complete\":1}\n{\"partial\":").expect("write");
        let mut file = File::open(&path).await.expect("open");
        let mut consumed = Vec::new();
        file.read_to_end(&mut consumed).await.expect("read to EOF");
        let offset = consumed.len() as u64;

        // The writer finishes the record after the read hit EOF and before
        // the watcher checks the path.
        let mut appender = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
        std::io::Write::write_all(&mut appender, b"2}\n").expect("append");
        drop(appender);

        let reopened = reopen_session_file_if_size_changed(&path, &file, offset)
            .await
            .expect("check the path");
        assert!(
            reopened.is_none(),
            "the open descriptor still has the appended bytes to read; reopening would discard \
             the buffered partial line"
        );
        let mut rest = Vec::new();
        file.read_to_end(&mut rest).await.expect("read the rest");
        assert_eq!(rest, b"2}\n");
    }

    /// The case reopening exists for still reopens: the path now names a
    /// different, populated file while the open descriptor sits at EOF on
    /// the old one (an empty placeholder atomically replaced), and a
    /// truncated file is reopened at its new end.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_replaced_or_truncated_file_is_reopened() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("replaced.jsonl");
        std::fs::write(&path, b"").expect("placeholder");
        let placeholder = File::open(&path).await.expect("open");
        let staged = dir.path().join("staged.jsonl");
        std::fs::write(&staged, b"{\"a\":1}\n").expect("stage");
        std::fs::rename(&staged, &path).expect("replace");
        let (_, resume) = reopen_session_file_if_size_changed(&path, &placeholder, 0)
            .await
            .expect("check")
            .expect("a replaced file is reopened");
        assert_eq!(resume, 0);

        let truncated = dir.path().join("truncated.jsonl");
        std::fs::write(&truncated, b"{\"a\":1}\n{\"b\":2}\n").expect("write");
        let open = File::open(&truncated).await.expect("open");
        std::fs::write(&truncated, b"{\"c\":3}\n").expect("truncate and rewrite");
        let (_, resume) = reopen_session_file_if_size_changed(&truncated, &open, 16)
            .await
            .expect("check")
            .expect("a truncated file is reopened");
        assert_eq!(resume, 8);
    }

    // ========================================================================
    // Agent Type Inference Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_claude_code() {
        let paths = [
            "/home/user/.claude/projects/-home-user-project/abc123.jsonl",
            "/Users/dev/.claude/projects/-Users-dev-code/session.jsonl",
            "~/.claude/projects/-tmp/test.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::ClaudeCode, "Failed for path: {}", path);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_codex() {
        let paths = [
            "/home/user/.codex/sessions/2025/01/15/session-id.rollout.jsonl",
            "/Users/dev/.codex/sessions/2024/12/01/abc.rollout.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::Codex, "Failed for path: {}", path);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_goose() {
        let paths = [
            "/home/user/.local/share/goose/sessions/20250115_143022.jsonl",
            "/Users/dev/.local/share/goose/sessions/20241201_090000.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::Goose, "Failed for path: {}", path);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_opencode() {
        let paths = [
            "/home/user/.local/share/opencode/opencode.db",
            "/home/user/.local/share/opencode/opencode-stable.db",
            "/Users/dev/.local/share/opencode/opencode.db",
            "/Users/dev/.local/share/opencode/opencode-stable.db",
            // Other release channels' stores (FSA2m class M2).
            "/home/user/.local/share/opencode/opencode-local.db",
            "/home/user/.local/share/opencode/opencode-next.db",
            "/home/user/.local/share/opencode/storage/session/global/ses_123.json",
            "/home/user/.local/share/opencode/sessions/session-123.json",
            "/Users/dev/.local/share/opencode/sessions/abc-def.json",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::OpenCode, "Failed for path: {}", path);
        }
    }

    /// OpenCode stores outside `~/.local/share` (FSA2w W1): on Windows a host
    /// that sets `XDG_DATA_HOME=%LOCALAPPDATA%` keeps OpenCode's store at
    /// `%LOCALAPPDATA%\opencode`, and any `XDG_DATA_HOME` moves it on every
    /// platform. The audit's discovery recognizes OpenCode files by this
    /// inference alone, so before the fix such a store was never discovered.
    /// Windows separators are classified on every host (paths may come from
    /// another machine), and look-alikes that are not an OpenCode data
    /// directory stay unknown.
    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_opencode_outside_the_xdg_default() {
        let log_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/session-watchers")
            .join(uuid::Uuid::new_v4().to_string())
            .join("infer_agent_type_opencode_outside_the_xdg_default.log");
        let opencode = [
            r"C:\Users\dev\AppData\Local\opencode\opencode.db",
            r"C:\Users\dev\AppData\Local\opencode\opencode-stable.db",
            r"C:\Users\dev\AppData\Local\opencode\opencode-local.db",
            r"C:\Users\dev\AppData\Local\opencode\storage\session\global\ses_123.json",
            r"C:\Users\dev\AppData\Local\opencode\sessions\session-123.json",
            "C:/Users/dev/AppData/Local/opencode/opencode.db",
            "/srv/xdg-data/opencode/opencode.db",
            "/srv/xdg-data/opencode/storage/session/0123abcd/ses_456.json",
            "opencode/opencode.db",
        ];
        let not_opencode = [
            // The store's name, outside a data directory named `opencode`.
            r"C:\Users\dev\AppData\Local\notopencode\opencode.db",
            "/srv/data/opencode.db",
            "/srv/data/opencode-old/opencode.db",
            // Other files of the data directory.
            r"C:\Users\dev\AppData\Local\opencode\storage\message\ses_1\msg_1.json",
            r"C:\Users\dev\AppData\Local\opencode\storage\part\msg_1\prt_1.json",
            r"C:\Users\dev\AppData\Local\opencode\storage\session_diff\ses_1.json",
            r"C:\Users\dev\AppData\Local\opencode\models.json",
            r"C:\Users\dev\AppData\Local\opencode\other.db",
        ];
        let mut log = String::new();
        let mut misclassified = Vec::new();
        for (paths, expect_opencode) in [(&opencode[..], true), (&not_opencode[..], false)] {
            for path in paths {
                let result = infer_agent_type_from_path(Path::new(path));
                log.push_str(&format!("{path} => {result:?}\n"));
                if (result == AgentType::OpenCode) != expect_opencode {
                    misclassified.push(*path);
                }
            }
        }
        let written = std::fs::create_dir_all(log_path.parent().expect("log dir"))
            .and_then(|()| std::fs::write(&log_path, &log));
        assert!(
            misclassified.is_empty(),
            "misclassified {misclassified:?}; log: {} ({} bytes, written: {written:?})",
            log_path.display(),
            log.len()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_grok() {
        let paths = [
            "/home/user/.grok/sessions/%2Fhome%2Fuser%2Fproject/019f139d-fb6a-7000-9a7e-c72159670611/chat_history.jsonl",
            "/Users/dev/.grok/sessions/%2Ftmp%2Fworkspace/019f1370-7842-7850-84e5-068818ecf3b7/chat_history.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::Grok, "Failed for path: {}", path);
        }
    }

    /// FSA2 round D, FSA1 class 9: Claude Code's workflow tool writes a
    /// journal beside the sub-agent transcripts it starts. The transcripts
    /// are Claude Code sessions; the journal is none.
    #[test]
    #[serial_test::parallel(env)]
    fn class9_claude_workflow_journal_is_not_inferred_as_a_claude_session() {
        let workflow = "/home/user/.claude/projects/-home-user-project/\
                        0b0e2f8e-0000-4000-8000-000000000001/subagents/workflows/wf_0b0e2f8e-001";
        assert_eq!(
            infer_agent_type_from_path(Path::new(&format!("{workflow}/agent-a0b0e2f8e.jsonl"))),
            AgentType::ClaudeCode
        );
        assert!(matches!(
            infer_agent_type_from_path(Path::new(&format!("{workflow}/journal.jsonl"))),
            AgentType::Unknown(_)
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_qwen() {
        let paths = [
            "/home/user/.qwen/projects/-home-user-project/chats/d9ba2ef0-c85a-42c5-a352-9b5f15ac946c.jsonl",
            "/Users/dev/.qwen/projects/-Users-dev-code/chats/f798a1d1-79dc-4c5c-ad78-9015a80433df.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::Qwen, "Failed for path: {}", path);
        }
    }

    /// Both transcripts under both data-root layouts classify as AntiGravity:
    /// the default `antigravity-cli` root, the `--app_data_dir=antigravity`
    /// root, and any other `--app_data_dir` name; so do the trajectory
    /// stores under an `antigravity*` root.
    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_antigravity_roots_and_transcripts() {
        for path in [
            "/home/user/.gemini/antigravity-cli/brain/c875e7a8-ca15-4b83-9e96-6498b7d3e0db/.system_generated/logs/transcript.jsonl",
            "/home/user/.gemini/antigravity-cli/brain/c875e7a8-ca15-4b83-9e96-6498b7d3e0db/.system_generated/logs/transcript_full.jsonl",
            "/home/user/.gemini/antigravity/brain/c875e7a8-ca15-4b83-9e96-6498b7d3e0db/.system_generated/logs/transcript_full.jsonl",
            "/home/user/.gemini/custom-root/brain/c875e7a8-ca15-4b83-9e96-6498b7d3e0db/.system_generated/logs/transcript.jsonl",
            // Historical `antigravity-cli/brain/…` shape without the logs
            // directory: both transcript names, not only the lossy one.
            "/home/user/.gemini/antigravity-cli/brain/c875e7a8-ca15-4b83-9e96-6498b7d3e0db/transcript.jsonl",
            "/home/user/.gemini/antigravity-cli/brain/c875e7a8-ca15-4b83-9e96-6498b7d3e0db/transcript_full.jsonl",
            // A conversation with no transcript is read from its trajectory
            // store, step by step and never as JSONL (FSA2m M4, M5).
            "/home/user/.gemini/antigravity/conversations/c875e7a8-ca15-4b83-9e96-6498b7d3e0db.db",
            "/home/user/.gemini/antigravity-ide/conversations/c875e7a8-ca15-4b83-9e96-6498b7d3e0db.pb",
        ] {
            assert_eq!(
                infer_agent_type_from_path(Path::new(path)),
                AgentType::AntiGravity,
                "{path}"
            );
        }
        for path in [
            "/home/user/.gemini/antigravity/brain/x/.system_generated/logs/chunks.jsonl",
            // Not conversations: the summary store, and a store outside a
            // `conversations/` directory.
            "/home/user/.gemini/antigravity/conversation_summaries.db",
            "/home/user/elsewhere/c875e7a8-ca15-4b83-9e96-6498b7d3e0db.db",
        ] {
            assert!(
                matches!(
                    infer_agent_type_from_path(Path::new(path)),
                    AgentType::Unknown(_)
                ),
                "{path}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_entry_parse_failures_count_whether_quiet_or_not() {
        let failures = EntryParseFailures::new();
        failures.record("Test", Some(3), &"bad line");
        failures.set_quiet(true);
        failures.record("Test", None, &"bad line");
        assert_eq!(failures.count(), 2);
        // Only the failure that carried an offset is located.
        assert_eq!(failures.offsets(), vec![3]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_agent_type_unknown() {
        let paths = [
            "/tmp/random.jsonl",
            "/home/user/documents/notes.json",
            "/var/log/agent.log",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert!(
                matches!(result, AgentType::Unknown(_)),
                "Expected Unknown for path: {}",
                path
            );
        }
    }

    // ========================================================================
    // Incremental Parser Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_incremental_parser_complete_lines() {
        let mut parser = IncrementalJsonlParser::new(0);

        let content = b"{\"type\":\"message\",\"content\":\"hello\"}\n{\"type\":\"message\",\"content\":\"world\"}\n";
        let results = parser.parse_new_content(content);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, 0); // First line at offset 0
        assert!(results[0].1.contains("hello"));
        assert!(results[1].1.contains("world"));

        assert_eq!(parser.offset(), content.len() as u64);
        assert!(!parser.has_partial_line());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_incremental_parser_partial_line() {
        let mut parser = IncrementalJsonlParser::new(0);

        // First chunk: incomplete line
        let chunk1 = b"{\"type\":\"messa";
        let results1 = parser.parse_new_content(chunk1);
        assert!(
            results1.is_empty(),
            "Incomplete line should not yield results"
        );
        assert!(parser.has_partial_line());

        // Second chunk: completes the line
        let chunk2 = b"ge\",\"content\":\"hello\"}\n";
        let results2 = parser.parse_new_content(chunk2);
        assert_eq!(results2.len(), 1);
        assert!(results2[0].1.contains("hello"));
        assert!(!parser.has_partial_line());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_incremental_parser_preserves_multibyte_utf8_across_reads() {
        let mut parser = IncrementalJsonlParser::new(0);
        let line = "{\"content\":\"truncate…without corruption\"}\n";
        let mut results = Vec::new();

        // One byte per read exercises boundaries after every byte of the
        // three-byte ellipsis as well as ordinary partial JSON boundaries.
        for byte in line.as_bytes() {
            results.extend(parser.parse_new_content(std::slice::from_ref(byte)));
        }

        assert_eq!(
            results,
            vec![(
                0,
                "{\"content\":\"truncate…without corruption\"}".to_string()
            )]
        );
        assert_eq!(parser.offset(), line.len() as u64);
        assert!(!parser.has_partial_line());
    }

    /// A store's session times are kept earliest first, each once, without
    /// the unset ones: OpenCode's `time_created` comes before its
    /// `time_updated` whichever order a reader passes them in.
    #[test]
    #[serial_test::parallel(env)]
    fn recorded_time_spans_are_ordered_and_skip_unset_times() {
        assert_eq!(recorded_time_span_ms([Some(50), Some(5)]), vec![5, 50]);
        assert_eq!(recorded_time_span_ms([Some(7), Some(7)]), vec![7]);
        assert_eq!(
            recorded_time_span_ms([None, Some(0), Some(-3), Some(9)]),
            vec![9]
        );
        assert_eq!(recorded_time_span_ms([None, None]), Vec::<i64>::new());
    }

    /// A JSONL file rewritten by Windows PowerShell 5.1 (`Out-File`,
    /// `Set-Content -Encoding UTF8`) starts with a UTF-8 byte order mark.
    /// It is not part of the first record, but its three bytes still count
    /// toward every offset; a BOM anywhere else is the record's own text.
    #[test]
    #[serial_test::parallel(env)]
    fn a_utf8_bom_is_dropped_only_at_the_start_of_the_file() {
        let content = "\u{feff}{\"a\":1}\n{\"b\":2}\n\u{feff}{\"c\":3}\n";
        let expected = vec![
            (0, "{\"a\":1}".to_string()),
            (11, "{\"b\":2}".to_string()),
            (19, "\u{feff}{\"c\":3}".to_string()),
        ];
        let mut parser = IncrementalJsonlParser::new(0);
        assert_eq!(parser.parse_new_content(content.as_bytes()), expected);
        assert_eq!(parser.offset(), content.len() as u64);

        // The same when every read is one byte, splitting the BOM itself.
        let mut parser = IncrementalJsonlParser::new(0);
        let mut results = Vec::new();
        for byte in content.as_bytes() {
            results.extend(parser.parse_new_content(std::slice::from_ref(byte)));
        }
        assert_eq!(results, expected);

        // A whole file written without a trailing newline.
        let mut parser = IncrementalJsonlParser::new(0);
        assert!(parser.parse_new_content("\u{feff}{\"a\":1}".as_bytes()).is_empty());
        assert_eq!(
            parser.take_complete_partial_line(),
            Some((0, "{\"a\":1}".to_string()))
        );

        // A read resumed past the start of the file keeps what it reads.
        let mut parser = IncrementalJsonlParser::new(8);
        assert_eq!(
            parser.parse_new_content("\u{feff}{\"b\":2}\n".as_bytes()),
            vec![(8, "\u{feff}{\"b\":2}".to_string())]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_incremental_parser_batched_writes() {
        let mut parser = IncrementalJsonlParser::new(0);

        // Multiple lines in single write
        let content = b"{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n{\"d\":4}\n{\"e\":5}\n";
        let results = parser.parse_new_content(content);

        assert_eq!(results.len(), 5, "Should parse all 5 lines");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_incremental_parser_empty_lines() {
        let mut parser = IncrementalJsonlParser::new(0);

        let content = b"\n{\"type\":\"message\"}\n\n\n{\"type\":\"result\"}\n";
        let results = parser.parse_new_content(content);

        // Should only return non-empty lines
        assert_eq!(results.len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_incremental_parser_reset() {
        let mut parser = IncrementalJsonlParser::new(0);

        let chunk1 = b"{\"partial\":";
        parser.parse_new_content(chunk1);
        assert!(parser.has_partial_line());

        parser.reset(1000);
        assert!(!parser.has_partial_line());
        assert_eq!(parser.offset(), 1000);
    }

    /// A log file of its own for one framing test, under the crate's
    /// `target/test-logs`; the assertions name it, with its size, on failure.
    fn framing_test_log(name: &str) -> std::path::PathBuf {
        let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/session-watchers-jsonl-framing");
        std::fs::create_dir_all(&directory).expect("create the framing test log directory");
        let path = directory.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "JSONL framing test log\n").expect("create the framing test log");
        path
    }

    /// `log` and its size, for an assertion message.
    fn framing_log_hint(log: &std::path::Path) -> String {
        let size = std::fs::metadata(log).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log.display())
    }

    /// Append `line` to `log`.
    fn framing_log_note(log: &std::path::Path, line: &str) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(log)
            .expect("open the framing test log");
        writeln!(file, "{line}").expect("write the framing test log");
    }

    /// Feed `input` to `parser` in reads of `chunk` bytes, as a watcher does.
    fn parse_in_chunks(
        parser: &mut IncrementalJsonlParser,
        input: &[u8],
        chunk: usize,
    ) -> Vec<(u64, String)> {
        let mut results = Vec::new();
        for piece in input.chunks(chunk) {
            results.extend(parser.parse_new_content(piece));
        }
        results
    }

    /// A synthetic JSONL stream with every framing edge case at once: a BOM,
    /// CRLF and bare-CR-LF lines, blank lines, multi-byte characters of two,
    /// three and four bytes, invalid UTF-8 (a stray continuation byte and a
    /// truncated two-byte sequence), a run of newline-dense short records, a
    /// record many reads long, and a final record with no newline.
    fn framing_edge_case_stream() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice("\u{feff}{\"first\":1}\r\n".as_bytes());
        bytes.extend_from_slice(b"\r\n\n\n");
        bytes.extend_from_slice("{\"text\":\"é … 😀\"}\n".as_bytes());
        bytes.extend_from_slice(b"{\"bad\":\"\x80\xc3\"}\r\n");
        bytes.extend_from_slice(b"{}\n{}\n{}\n{}\n");
        let long = "long é…😀 ".repeat(1_000);
        bytes.extend_from_slice(format!("{{\"long\":\"{long}\"}}\n").as_bytes());
        bytes.extend_from_slice(b"{\"tail\":true}");
        bytes
    }

    /// FSA2m (`codex 0.157.1 kind=timeout` on m1): the framing searched the
    /// whole buffered partial line for a newline again on every read, so a
    /// record of `L` bytes read `c` bytes at a time cost `L²/2c` bytes of
    /// searching. Every read size must now frame the same records as one
    /// whole-buffer read, leave the parser in the same state, and search each
    /// byte at most once.
    #[test]
    #[serial_test::parallel(env)]
    fn jsonl_framing_is_the_same_for_every_read_size_and_scans_each_byte_once() {
        let log = framing_test_log("every-read-size");
        let input = framing_edge_case_stream();
        let mut whole = IncrementalJsonlParser::new(0);
        let expected = whole.parse_new_content(&input);
        framing_log_note(
            &log,
            &format!("input_bytes={} records={}", input.len(), expected.len()),
        );

        // The whole-buffer parse itself: CR and BOM gone, blank lines skipped,
        // invalid UTF-8 replaced, the unterminated record still buffered.
        let texts: Vec<&str> = expected.iter().map(|(_, text)| text.as_str()).collect();
        assert_eq!(texts.len(), 8, "{}", framing_log_hint(&log));
        assert_eq!(texts[0], "{\"first\":1}", "{}", framing_log_hint(&log));
        assert_eq!(
            texts[1],
            "{\"text\":\"é … 😀\"}",
            "{}",
            framing_log_hint(&log)
        );
        assert_eq!(
            texts[2],
            "{\"bad\":\"\u{fffd}\u{fffd}\"}",
            "{}",
            framing_log_hint(&log)
        );
        assert!(
            texts[7].starts_with("{\"long\":"),
            "{}",
            framing_log_hint(&log)
        );
        assert!(whole.has_partial_line(), "{}", framing_log_hint(&log));

        let tail_offset = (input.len() - b"{\"tail\":true}".len()) as u64;
        let read_sizes = (1..=97).chain([4_096, 8_191, 8_192, 8_193, 65_536, input.len()]);
        for chunk in read_sizes {
            let mut parser = IncrementalJsonlParser::new(0);
            let results = parse_in_chunks(&mut parser, &input, chunk);
            let scanned = parser.newline_scan_bytes();
            framing_log_note(&log, &format!("chunk={chunk} scanned={scanned}"));
            assert!(
                scanned <= input.len() as u64,
                "read size {chunk}: searched {scanned} bytes for {} bytes of input; {}",
                input.len(),
                framing_log_hint(&log)
            );
            assert_eq!(
                results,
                expected,
                "read size {chunk}; {}",
                framing_log_hint(&log)
            );
            assert_eq!(
                (
                    parser.offset(),
                    parser.complete_offset(),
                    parser.has_partial_line()
                ),
                (input.len() as u64, tail_offset, true),
                "read size {chunk}; {}",
                framing_log_hint(&log)
            );
            assert_eq!(
                parser.take_complete_partial_line(),
                Some((tail_offset, "{\"tail\":true}".to_string())),
                "read size {chunk}; {}",
                framing_log_hint(&log)
            );
        }
    }

    /// Read boundaries right at, just before and just after a newline, and a
    /// read that consumes the buffer and leaves a remainder for the next one.
    #[test]
    #[serial_test::parallel(env)]
    fn jsonl_framing_handles_reads_that_end_at_or_around_a_newline() {
        let log = framing_test_log("newline-boundaries");
        let mut parser = IncrementalJsonlParser::new(0);
        // A read that ends exactly on the newline consumes the whole buffer.
        assert_eq!(
            parser.parse_new_content(b"{\"a\":1}\n"),
            vec![(0, "{\"a\":1}".to_string())],
            "{}",
            framing_log_hint(&log)
        );
        assert!(!parser.has_partial_line(), "{}", framing_log_hint(&log));
        // A read that ends on the CR of a CRLF, then one that starts with
        // its LF and goes on into the next record.
        assert!(
            parser.parse_new_content(b"{\"b\":2}\r").is_empty(),
            "{}",
            framing_log_hint(&log)
        );
        assert_eq!(
            parser.parse_new_content(b"\n{\"c\":3}\n{\"d\""),
            vec![(8, "{\"b\":2}".to_string()), (17, "{\"c\":3}".to_string())],
            "{}",
            framing_log_hint(&log)
        );
        assert_eq!(parser.complete_offset(), 25, "{}", framing_log_hint(&log));
        // The remainder the last read left is completed by a read that is
        // only a newline.
        assert!(
            parser.parse_new_content(b":4}").is_empty(),
            "{}",
            framing_log_hint(&log)
        );
        assert_eq!(
            parser.parse_new_content(b"\n"),
            vec![(25, "{\"d\":4}".to_string())],
            "{}",
            framing_log_hint(&log)
        );
        assert_eq!(
            (
                parser.offset(),
                parser.complete_offset(),
                parser.has_partial_line()
            ),
            (33, 33, false),
            "{}",
            framing_log_hint(&log)
        );
        assert!(
            parser.newline_scan_bytes() <= 33,
            "{}",
            framing_log_hint(&log)
        );
    }

    /// A watcher resets the parser when it finds its file truncated (to 0)
    /// or replaced (to the offset it resumes at). A reset drops the buffered
    /// partial line, so the newline search must start over too: a parser
    /// reset in the middle of a long record frames what follows exactly as
    /// a fresh parser at that offset does, and searches it once.
    #[test]
    #[serial_test::parallel(env)]
    fn jsonl_framing_after_a_reset_matches_a_fresh_parser() {
        let log = framing_test_log("reset");
        let input = framing_edge_case_stream();
        let mut whole = IncrementalJsonlParser::new(0);
        let expected = whole.parse_new_content(&input);
        let long_start = expected
            .iter()
            .find(|(_, text)| text.starts_with("{\"long\":"))
            .map(|(offset, _)| *offset as usize)
            .expect("the stream has a long record");

        for resume_at in [0, long_start] {
            let mut parser = IncrementalJsonlParser::new(0);
            // Read into the middle of the long record, then reset.
            parse_in_chunks(&mut parser, &input[..long_start + 5_000], 64);
            assert!(parser.has_partial_line(), "{}", framing_log_hint(&log));
            let scanned_before_reset = parser.newline_scan_bytes();
            parser.reset(resume_at as u64);
            assert!(!parser.has_partial_line(), "{}", framing_log_hint(&log));

            let results = parse_in_chunks(&mut parser, &input[resume_at..], 64);
            let scanned = parser.newline_scan_bytes() - scanned_before_reset;
            framing_log_note(
                &log,
                &format!("resume_at={resume_at} scanned_after_reset={scanned}"),
            );
            let wanted: Vec<_> = expected
                .iter()
                .filter(|(offset, _)| *offset as usize >= resume_at)
                .cloned()
                .collect();
            assert_eq!(
                results,
                wanted,
                "resume at {resume_at}; {}",
                framing_log_hint(&log)
            );
            assert_eq!(
                parser.offset(),
                input.len() as u64,
                "{}",
                framing_log_hint(&log)
            );
            assert!(
                scanned <= (input.len() - resume_at) as u64,
                "resume at {resume_at}: searched {scanned} bytes; {}",
                framing_log_hint(&log)
            );
        }
    }

    // ========================================================================
    // Content Hash Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_content_hash_identical() {
        let hash1 = content_hash("Hello, world!");
        let hash2 = content_hash("Hello, world!");
        assert_eq!(hash1, hash2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_content_hash_whitespace_normalization() {
        let hash1 = content_hash("Hello,  world!");
        let hash2 = content_hash("Hello, world!");
        let hash3 = content_hash("  Hello,   world!  ");

        // All should normalize to the same hash
        assert_eq!(hash1, hash2);
        assert_eq!(hash2, hash3);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_content_hash_different_content() {
        let hash1 = content_hash("Hello, world!");
        let hash2 = content_hash("Goodbye, world!");
        assert_ne!(hash1, hash2);
    }

    // ========================================================================
    // SessionFileEvent Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_file_event_creation() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::AgentMessage {
                content: "Hello, I'll help you.".to_string(),
                is_thinking: false,
            },
            1024,
            AgentType::ClaudeCode,
        );

        assert_eq!(event.event_id, "event-001");
        assert_eq!(event.file_offset, 1024);
        assert_eq!(event.agent_type, AgentType::ClaudeCode);
        assert!(event.raw_json.is_none());
        assert_eq!(event.message_content(), Some("Hello, I'll help you."));
        assert!(!event.is_thinking());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_file_event_with_raw_json() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::AgentMessage {
                content: "Hello".to_string(),
                is_thinking: false,
            },
            0,
            AgentType::Codex,
        )
        .with_raw_json(r#"{"type":"message","content":"Hello"}"#.to_string());

        assert!(event.raw_json.is_some());
        assert!(event.raw_json.unwrap().contains("message"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_file_event_thinking_message() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::AgentMessage {
                content: "Let me think...".to_string(),
                is_thinking: true,
            },
            0,
            AgentType::ClaudeCode,
        );

        assert!(event.is_thinking());
        assert_eq!(event.message_content(), Some("Let me think..."));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_file_event_tool_use() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::ToolUse {
                tool_name: "read_file".to_string(),
                tool_id: Some("toolu_123".to_string()),
                args: serde_json::json!({"path": "test.txt"}),
            },
            0,
            AgentType::ClaudeCode,
        );

        assert!(event.message_content().is_none());
        assert!(!event.is_thinking());
    }

    // ========================================================================
    // SessionEntryType Serialization Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_entry_type_serialization() {
        let entries = vec![
            SessionEntryType::AgentMessage {
                content: "Hello".to_string(),
                is_thinking: false,
            },
            SessionEntryType::UserMessage {
                content: "Hi there".to_string(),
            },
            SessionEntryType::ToolUse {
                tool_name: "read".to_string(),
                tool_id: Some("id-123".to_string()),
                args: serde_json::json!({"path": "test.txt"}),
            },
            SessionEntryType::ToolResult {
                tool_id: "id-123".to_string(),
                content: "File contents".to_string(),
                is_error: false,
            },
            SessionEntryType::SessionHeader {
                session_id: "sess-001".to_string(),
                cwd: "/workspace".to_string(),
                metadata: serde_json::json!({"version": "1.0"}),
            },
            SessionEntryType::Unknown {
                description: "Unrecognized entry".to_string(),
            },
        ];

        for entry in entries {
            let json = serde_json::to_string(&entry).expect("Failed to serialize");
            let deserialized: SessionEntryType =
                serde_json::from_str(&json).expect("Failed to deserialize");
            assert_eq!(entry, deserialized);
        }
    }

    // ========================================================================
    // SessionEntryType -> ObservedEventKind Conversion Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_message_converts_to_observed_event() {
        use ah_core::observed_events::ObservedEventKind;

        let entry = SessionEntryType::AgentMessage {
            content: "I'll help you fix that.".to_string(),
            is_thinking: false,
        };
        let result = entry.to_observed_event_kind();
        assert!(result.is_some());
        if let Some(ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        }) = result
        {
            assert_eq!(content, "I'll help you fix that.");
            assert!(!is_thinking);
        } else {
            panic!("Expected AgentMessage");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_thinking_message_converts_to_observed_event() {
        use ah_core::observed_events::ObservedEventKind;

        let entry = SessionEntryType::AgentMessage {
            content: "Let me think step by step...".to_string(),
            is_thinking: true,
        };
        let result = entry.to_observed_event_kind();
        assert!(result.is_some());
        if let Some(ObservedEventKind::AgentMessage { is_thinking, .. }) = result {
            assert!(is_thinking);
        } else {
            panic!("Expected AgentMessage");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_user_message_converts_to_observed_event() {
        use ah_core::observed_events::ObservedEventKind;

        let entry = SessionEntryType::UserMessage {
            content: "Fix the bug in main.rs".to_string(),
        };
        let result = entry.to_observed_event_kind();
        assert!(result.is_some());
        if let Some(ObservedEventKind::UserMessage { content }) = result {
            assert_eq!(content, "Fix the bug in main.rs");
        } else {
            panic!("Expected UserMessage");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_use_converts_to_observed_event() {
        use ah_core::observed_events::ObservedEventKind;

        let entry = SessionEntryType::ToolUse {
            tool_name: "read_file".to_string(),
            tool_id: Some("toolu_123".to_string()),
            args: serde_json::json!({"path": "src/main.rs"}),
        };
        let result = entry.to_observed_event_kind();
        assert!(result.is_some());
        if let Some(ObservedEventKind::ToolExecution {
            tool_name,
            args,
            result,
            duration_ms,
        }) = result
        {
            assert_eq!(tool_name, "read_file");
            assert_eq!(args["path"], "src/main.rs");
            assert_eq!(result.content, "");
            assert!(!result.is_error);
            assert_eq!(duration_ms, 0);
        } else {
            panic!("Expected ToolExecution");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_result_returns_none() {
        let entry = SessionEntryType::ToolResult {
            tool_id: "toolu_123".to_string(),
            content: "File contents here".to_string(),
            is_error: false,
        };
        assert!(entry.to_observed_event_kind().is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_header_converts_to_observed_event() {
        use ah_core::observed_events::ObservedEventKind;

        let entry = SessionEntryType::SessionHeader {
            session_id: "sess-001".to_string(),
            cwd: "/workspace".to_string(),
            metadata: serde_json::json!({"version": "1.0", "model": "claude-sonnet-4-20250514"}),
        };
        let result = entry.to_observed_event_kind();
        assert!(result.is_some());
        if let Some(ObservedEventKind::SessionInfo {
            session_id,
            cwd,
            metadata,
        }) = result
        {
            assert_eq!(session_id, "sess-001");
            assert_eq!(cwd, "/workspace");
            assert_eq!(metadata["version"], "1.0");
        } else {
            panic!("Expected SessionInfo");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_unknown_returns_none() {
        let entry = SessionEntryType::Unknown {
            description: "Unrecognized entry".to_string(),
        };
        assert!(entry.to_observed_event_kind().is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_all_convertible_entry_types_produce_events() {
        // Verify that every SessionEntryType except ToolResult and Unknown
        // produces a valid ObservedEventKind
        let convertible_entries = vec![
            SessionEntryType::AgentMessage {
                content: "Hello".to_string(),
                is_thinking: false,
            },
            SessionEntryType::UserMessage {
                content: "Hi".to_string(),
            },
            SessionEntryType::ToolUse {
                tool_name: "bash".to_string(),
                tool_id: None,
                args: serde_json::json!({}),
            },
            SessionEntryType::SessionHeader {
                session_id: "s1".to_string(),
                cwd: "/tmp".to_string(),
                metadata: serde_json::json!({}),
            },
        ];

        for entry in &convertible_entries {
            assert!(
                entry.to_observed_event_kind().is_some(),
                "Expected Some for {:?}",
                entry
            );
        }

        let non_convertible_entries = vec![
            SessionEntryType::ToolResult {
                tool_id: "id".to_string(),
                content: "result".to_string(),
                is_error: false,
            },
            SessionEntryType::Unknown {
                description: "unknown".to_string(),
            },
        ];

        for entry in &non_convertible_entries {
            assert!(
                entry.to_observed_event_kind().is_none(),
                "Expected None for {:?}",
                entry
            );
        }
    }
}
