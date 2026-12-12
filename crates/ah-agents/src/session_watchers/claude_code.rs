// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code Session File Watcher
//!
//! This module provides [`ClaudeCodeSessionWatcher`] for monitoring Claude Code
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! Claude Code session files are stored at:
//! ```text
//! $CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl   (CLAUDE_CONFIG_DIR defaults to ~/.claude)
//! ```
//!
//! `<slug>` replaces every character of the working directory other than an
//! ASCII letter or digit with `-`, e.g. `/home/user/project` becomes
//! `-home-user-project` ([`crate::claude_code::session_store::claude_project_slug`]).
//!
//! # Entry Format
//!
//! Each line in the JSONL file contains a [`ClaudeSessionEntry`] with fields
//! like `parentUuid`, `type`, `message`, `uuid`, and `timestamp`. Entry types
//! include "user" for user messages and "assistant" for agent responses.
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::ClaudeCodeSessionWatcher;
//! use std::path::PathBuf;
//!
//! let path = PathBuf::from("/home/user/.claude/projects/-home-user-code/session.jsonl");
//! let mut watcher = ClaudeCodeSessionWatcher::new(path);
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    ParentChainGate, SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherError,
    SessionWatcherResult, TailWake, WatchStart, byte_offset_reached_end,
    reopen_session_file_if_size_changed,
};

// Re-export Claude session entry types for parsing
use crate::claude_code::{ClaudeContent, ClaudeContentBlock, ClaudeSessionEntry};

/// The values of the top-level `type` field that Claude Code writes into a
/// session transcript, conversational (`user`, `assistant`) or not.
///
/// `user` and `assistant` records, and the `queued_command` attachment (a
/// prompt that reached the model while a turn ran), become conversation
/// events, and a `pr-link` record a metadata-only `SessionHeader`; the rest
/// carry session metadata (permission mode, cost, the last prompt, file
/// history, titles, API request digests, …) or context injected for the
/// model, and are forwarded as `Unknown` events
/// ([`ClaudeCodeSessionWatcher::ignored_reason`] names why each is not
/// converted). The list is what the import audit
/// (`specs/Fleet-Session-Archive.md` §6) found in Claude Code 2.1.170–2.1.300
/// transcripts on the fleet (`agent-setting` and `continued-in` first in
/// eli-pc's 2.1.280 store, FSA2w), plus `summary`, which older versions
/// write; see `docs/research/Claude-Session-File-Format.md`, "Non-message
/// records".
///
/// It lets a one-shot read tell a Claude Code transcript with nothing to
/// convert from a file that is not a Claude Code transcript at all
/// ([`super::one_shot::holds_recognized_records`]). A record type missing
/// from it makes a metadata-only transcript of that type a refused read, which
/// the audit reports as `read:no-events` with the record's signature, and is
/// then added here.
pub const CLAUDE_RECORD_TYPES: &[&str] = &[
    "user",
    "assistant",
    "system",
    "summary",
    "attachment",
    "agent-name",
    "agent-setting",
    "ai-title",
    "api-request",
    "api-request-blob",
    "api-request-shape",
    "artifact-autoreact-ledger",
    "artifact-comment-monitor",
    "atis-latch",
    "bridge-session",
    "continued-in",
    "cost-state",
    "custom-title",
    "file-history-delta",
    "file-history-snapshot",
    "fork-context-ref",
    "frame-link",
    "history-suppression",
    "last-prompt",
    "mode",
    "permission-mode",
    "pr-link",
    "queue-operation",
    "session-owner",
    "tools-used",
];

/// Whether `record_type` is a top-level `type` Claude Code writes
/// ([`CLAUDE_RECORD_TYPES`]).
pub fn is_claude_record_type(record_type: &str) -> bool {
    CLAUDE_RECORD_TYPES.contains(&record_type)
}

/// The top-level record types the reader knows and deliberately does not
/// convert, with the reason ([`ClaudeCodeSessionWatcher::ignored_reason`]).
///
/// Claude Code 2.1 classifies each type it writes when it loads a
/// transcript: `user`, `assistant`, `system` and `attachment` are the
/// transcript, and every type here is session state ("last wins") or a log
/// kept beside it. None of them has a `parentUuid` place in the thread
/// Claude Code replays on resume.
const CLAUDE_IGNORED_RECORD_TYPES: &[(&str, IgnoredRecordReason)] = &[
    ("summary", IgnoredRecordReason::SessionMetadata),
    ("ai-title", IgnoredRecordReason::SessionMetadata),
    ("agent-name", IgnoredRecordReason::SessionMetadata),
    // The session's agent setting (`agentSetting`), "last wins" state beside
    // `agent-name` in Claude Code 2.1.280's loader table.
    ("agent-setting", IgnoredRecordReason::SessionMetadata),
    ("mode", IgnoredRecordReason::SessionMetadata),
    ("permission-mode", IgnoredRecordReason::SessionMetadata),
    ("cost-state", IgnoredRecordReason::SessionMetadata),
    ("atis-latch", IgnoredRecordReason::SessionMetadata),
    ("bridge-session", IgnoredRecordReason::SessionMetadata),
    ("history-suppression", IgnoredRecordReason::SessionMetadata),
    // The account and organization the session belongs to (ids only), which
    // Claude Code 2.1.300 and later write (m4's audit, FSA8).
    ("session-owner", IgnoredRecordReason::SessionMetadata),
    // `fork-context-ref` names the session a fork came from
    // (`parentSessionId`), `continued-in` the session this one was continued
    // in (`continuedInSessionId`; 2.1.280's `/resume` then hides this one).
    // Both are links between sessions, which the import carries with the
    // session's parent links (Fleet-Session-Archive FSA3), not conversation.
    ("fork-context-ref", IgnoredRecordReason::SessionMetadata),
    ("continued-in", IgnoredRecordReason::SessionMetadata),
    ("last-prompt", IgnoredRecordReason::SessionMetadata),
    // The title the user gave the session (`customTitle`, `/rename`),
    // "last wins" beside `ai-title` in the loader table (2.1.272), and the
    // names of the tools the session has used (`tools`, a list of tool
    // names; "last wins", 2.1.280+), carried into a branch of the session.
    // Session state, not turns.
    ("custom-title", IgnoredRecordReason::SessionMetadata),
    ("tools-used", IgnoredRecordReason::SessionMetadata),
    // The artifact panel's bookkeeping (Claude Code 2.1.220): `frame-link`
    // links the session to an artifact it made ("accumulate" in the bundle's
    // table; `artifactCount`, and `frameUrl`, `path`, `title` once the
    // artifact is published), `artifact-autoreact-ledger` ("last wins") and
    // `artifact-comment-monitor` ("accumulate") track each artifact's comment
    // threads. The conversation that made the artifact is the thread's own.
    ("frame-link", IgnoredRecordReason::SessionMetadata),
    (
        "artifact-autoreact-ledger",
        IgnoredRecordReason::SessionMetadata,
    ),
    (
        "artifact-comment-monitor",
        IgnoredRecordReason::SessionMetadata,
    ),
    ("file-history-snapshot", IgnoredRecordReason::FileHistory),
    ("file-history-delta", IgnoredRecordReason::FileHistory),
    ("api-request", IgnoredRecordReason::ApiRequestLog),
    ("api-request-blob", IgnoredRecordReason::ApiRequestLog),
    ("api-request-shape", IgnoredRecordReason::ApiRequestLog),
    ("queue-operation", IgnoredRecordReason::QueueLog),
];

/// The `system` record subtypes that are status lines of Claude Code's UI.
const CLAUDE_UI_NOTICE_SUBTYPES: &[&str] = &[
    "informational",
    "local_command",
    "turn_duration",
    "stop_hook_summary",
    "api_error",
    "scheduled_task_fire",
    "away_summary",
    "agents_killed",
    "bridge_status",
    "compact_boundary",
    // The warning Claude Code shows when the API refused a response and it
    // retried on a fallback model (`originalModel`, `fallbackModel`). The
    // retracted response it names (`retractedMessageUuids`) is still in the
    // file and converts as written.
    "model_refusal_fallback",
    // The same warning when Claude Code did not retry (2.1.263, 2.1.280:
    // `apiRefusalCategory`, `apiRefusalExplanation`, `originalModel`,
    // `refusedUserMessageUuid`). Its `content` is a canned line (one text in
    // all 12 on eli-pc); the refused response is an `assistant` record with
    // `stop_reason` `refusal` earlier in the file, which converts as written.
    // The AHR has no notice event to carry it (`SessionEntryType`), so it is
    // a UI status line like its sibling.
    "model_refusal_no_fallback",
];

/// The `attachment` kinds (`attachment.type`) the reader knows and does not
/// convert. Every one is context Claude Code renders for the model next to
/// a turn; none is something the user or the model said. `queued_command`
/// is not here: it is a prompt, and converts.
const CLAUDE_IGNORED_ATTACHMENTS: &[(&str, IgnoredRecordReason)] = &[
    ("instructions", IgnoredRecordReason::Instructions),
    ("nested_memory", IgnoredRecordReason::Instructions),
    ("skill_listing", IgnoredRecordReason::Instructions),
    ("invoked_skills", IgnoredRecordReason::Instructions),
    ("dynamic_skill", IgnoredRecordReason::Instructions),
    ("deferred_tools_delta", IgnoredRecordReason::Instructions),
    ("deferred_tools_record", IgnoredRecordReason::Instructions),
    ("mcp_instructions_delta", IgnoredRecordReason::Instructions),
    ("agent_listing_delta", IgnoredRecordReason::Instructions),
    ("command_permissions", IgnoredRecordReason::Instructions),
    ("file", IgnoredRecordReason::InjectedContext),
    (
        "compact_file_reference",
        IgnoredRecordReason::InjectedContext,
    ),
    ("edited_text_file", IgnoredRecordReason::InjectedContext),
    (
        "hook_additional_context",
        IgnoredRecordReason::InjectedContext,
    ),
    ("hook_system_message", IgnoredRecordReason::InjectedContext),
    ("hook_success", IgnoredRecordReason::InjectedContext),
    ("hook_cancelled", IgnoredRecordReason::InjectedContext),
    (
        "hook_non_blocking_error",
        IgnoredRecordReason::InjectedContext,
    ),
    ("task_status", IgnoredRecordReason::InjectedContext),
    ("task_reminder", IgnoredRecordReason::InjectedContext),
    ("goal_status", IgnoredRecordReason::InjectedContext),
    (
        "read_truncation_notice",
        IgnoredRecordReason::InjectedContext,
    ),
    // The plan file Claude Code re-injects after a compaction ("A plan file
    // exists from plan mode at … Plan contents: …"); the UI shows only "Plan
    // file referenced". The plan is the input of the session's
    // `ExitPlanMode` call, which converts: on m4 every one of the nine
    // references' contents is also in such a call of its transcript.
    ("plan_file_reference", IgnoredRecordReason::InjectedContext),
    // The IDE's or language server's diagnostics for the files the turn
    // touched (`files[].uri`, `files[].diagnostics[]`), rendered for the model
    // as a meta `<new-diagnostics>` message; the UI shows only a "Found N new
    // diagnostic issues" line. Written by the IDE, not a turn; the raw line
    // keeps it.
    ("diagnostics", IgnoredRecordReason::InjectedContext),
    // A note rendered for the model next to a Bash result (`toolUseID`; no
    // text of its own) on who the command's output is for (2.1.272, gated
    // by `CLAUDE_CODE_BASH_OUTPUT_AUDIENCE_NOTE`). The result is its call's
    // own record.
    (
        "bash_output_audience_note",
        IgnoredRecordReason::InjectedContext,
    ),
    ("date", IgnoredRecordReason::RuntimeState),
    ("date_change", IgnoredRecordReason::RuntimeState),
    ("environment", IgnoredRecordReason::RuntimeState),
    ("session_context", IgnoredRecordReason::RuntimeState),
    ("model", IgnoredRecordReason::RuntimeState),
    ("auto_mode", IgnoredRecordReason::RuntimeState),
    ("credential_org", IgnoredRecordReason::RuntimeState),
    ("remote_session_change", IgnoredRecordReason::RuntimeState),
    ("silent_turn_reminder", IgnoredRecordReason::RuntimeState),
    ("total_tokens_reminder", IgnoredRecordReason::RuntimeState),
    ("thinking_drop", IgnoredRecordReason::RuntimeState),
    // Like `thinking_drop`: earlier thinking was left out of the context
    // sent to the model (`scope`, 2.1.263); the thinking records stay.
    ("thinking_stripped", IgnoredRecordReason::RuntimeState),
    ("prompt_snapshot", IgnoredRecordReason::RuntimeState),
    ("batching_reminder_sent", IgnoredRecordReason::RuntimeState),
    ("ultrathink_effort", IgnoredRecordReason::RuntimeState),
    // The plan-mode reminders: the session is in plan mode (`reminderType`,
    // `planFilePath`, `planExists`, `isSubAgent`) or has left it.
    ("plan_mode", IgnoredRecordReason::RuntimeState),
    ("plan_mode_exit", IgnoredRecordReason::RuntimeState),
    // The scheduled (cron) tasks a session carries over to its continuation
    // (`tasks[]`: `id`, `cron`, `prompt`, `createdAt`, `recurring`; `ended`,
    // `otherArmed`, `wakeup`), 2.1.300+. Scheduler state: a task's prompt
    // reaches the conversation as its own record when it fires
    // (`system/scheduled_task_fire`).
    ("session_cron_carry", IgnoredRecordReason::RuntimeState),
];

/// The description of the `Unknown` event a record Claude Code wrote again
/// converts to ([`ClaudeCodeSessionWatcher::parse_record_once`]).
const RECORD_WRITTEN_AGAIN: &str =
    "Claude Code record written again (an identical copy already converted)";

/// The records of one Claude Code transcript read so far, which tell a
/// record Claude Code wrote again from its first copy
/// ([`ClaudeCodeSessionWatcher::parse_record_once`]). The watch loop keeps
/// one per watch, and the import audit one per file
/// ([`ClaudeCodeSessionWatcher::ignored_reason_in_order`]), so both decide
/// alike.
///
/// A copy is a record that carries a `uuid` and whose line is identical to
/// an earlier line of the file. Only an identical line is a copy: a record
/// that reuses an earlier record's `uuid` with different content is not
/// shown to be the same message, and dropping it would lose that content, so
/// it converts as written (`specs/Native-Session-Migration.md` R2, "A record
/// written again"). Every line with a `uuid` costs one SHA-256 digest
/// (32 bytes), not its text.
#[derive(Debug, Default)]
pub struct ClaudeRecordsSeen {
    digests: HashSet<[u8; 32]>,
}

impl ClaudeRecordsSeen {
    /// Note the record read now: `line`, its JSONL text, which carries the
    /// record `uuid` `uuid`. `true` when an earlier record of the file had
    /// the same text: this record is a copy. A record without a `uuid` is
    /// not threaded and never a copy.
    pub fn is_copy(&mut self, uuid: &str, line: &str) -> bool {
        use sha2::Digest as _;
        if uuid.is_empty() {
            return false;
        }
        // The converters' record text: no line terminator, no leading BOM.
        let text = line.trim().trim_start_matches('\u{feff}');
        !self.digests.insert(sha2::Sha256::digest(text.as_bytes()).into())
    }
}

/// The model Claude Code reports running: the `message.model` of the
/// transcript's main-thread assistant records, as a session that named no
/// model at launch learns it (`specs/Auto-Daemonization.md` § AHR streaming
/// upstream, step 0).
///
/// [`Self::observe`] answers a model only when it differs from the last one
/// answered, so a session's first assistant message reports it and a later
/// one only a change (`/model`). It skips what is no model: a sub-agent's
/// record (`isSidechain`, which may run a model of its own), a blank value,
/// and the [`crate::claude_code::SYNTHETIC_MODEL`] Claude Code writes on the
/// messages it makes up itself (an API error, an interruption).
#[derive(Debug, Default)]
pub struct ClaudeReportedModel {
    reported: Option<String>,
}

impl ClaudeReportedModel {
    /// The model `event` reports, when it is a new one.
    pub fn observe(&mut self, event: &SessionFileEvent) -> Option<String> {
        // Every event of a record carries the same line: read it once.
        if event.record_part != 0
            || !matches!(
                event.entry_type,
                SessionEntryType::AgentMessage { .. } | SessionEntryType::ToolUse { .. }
            )
        {
            return None;
        }
        let record: serde_json::Value = serde_json::from_str(event.raw_json.as_deref()?).ok()?;
        if record.get("type").and_then(serde_json::Value::as_str) != Some("assistant")
            || record.get("isSidechain").and_then(serde_json::Value::as_bool) == Some(true)
        {
            return None;
        }
        let model = record.pointer("/message/model")?.as_str()?.trim();
        if model.is_empty()
            || model == crate::claude_code::SYNTHETIC_MODEL
            || self.reported.as_deref() == Some(model)
        {
            return None;
        }
        self.reported = Some(model.to_string());
        self.reported.clone()
    }
}

/// What [`ClaudeCodeSessionWatcher::collect_record_uuids`] could not read
/// a record `uuid` from.
#[derive(Debug, Default)]
struct RecordUuidScan {
    /// Complete lines that are not JSON.
    unparsed_lines: usize,
    /// Whether the scan ended inside a line (no newline after the last
    /// bytes read): a record still being written, or a file written without
    /// its final newline.
    trailing_partial_line: bool,
}

/// An attachment payload's `type`.
fn attachment_type(attachment: Option<&serde_json::Value>) -> Option<&str> {
    attachment?.get("type")?.as_str()
}

/// The prompt of a `queued_command` attachment: input that reached the
/// model while a turn was running (a prompt the user typed, a background
/// task's notification, an automatic continuation), which Claude Code
/// records as an attachment of the running turn rather than as a `user`
/// record. `prompt` is a string, or content blocks whose text blocks are
/// joined. `None` for any other attachment, or a prompt without text.
fn queued_command_prompt(attachment: Option<&serde_json::Value>) -> Option<String> {
    let attachment = attachment?;
    if attachment_type(Some(attachment)) != Some("queued_command") {
        return None;
    }
    let text = match attachment.get("prompt")? {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

/// The `SessionHeader` metadata of a `pr-link` record, or `None` when the
/// record names no PR URL.
///
/// Claude Code writes `pr-link` (`prNumber`, `prUrl`, `prRepository`,
/// `sessionId`, `timestamp`) from `linkSessionToPR` when it links the session
/// to a pull request, and rewrites it as the session goes on ("last wins").
/// It is session metadata, not a turn, and it is often the only place the
/// transcript names the PR (on nixos-ci-bare-002, 24 of 25 linked PR URLs
/// occur in no other record of their transcript). It therefore converts to
/// a `SessionHeader` that carries only metadata: an empty session ID and
/// cwd, so that it is never taken for the session's identity, and the PR
/// under the keys [`ah_core::SESSION_INFO_PR_URL`],
/// [`ah_core::SESSION_INFO_PR_NUMBER`] and
/// [`ah_core::SESSION_INFO_PR_REPOSITORY`]. The AHR keeps it as a
/// `SessionInfo` event, so the PR URL reaches the archive and its index
/// (`specs/Fleet-Session-Archive.md` §4).
fn pr_link_metadata(record: &serde_json::Value) -> Option<serde_json::Value> {
    let url = record
        .get("prUrl")
        .and_then(serde_json::Value::as_str)
        .filter(|url| !url.trim().is_empty())?;
    let mut metadata = serde_json::Map::new();
    metadata.insert(ah_core::SESSION_INFO_PR_URL.to_string(), url.into());
    if let Some(number) = record.get("prNumber").filter(|number| !number.is_null()) {
        metadata.insert(ah_core::SESSION_INFO_PR_NUMBER.to_string(), number.clone());
    }
    if let Some(repository) = record.get("prRepository").and_then(serde_json::Value::as_str) {
        metadata.insert(
            ah_core::SESSION_INFO_PR_REPOSITORY.to_string(),
            repository.into(),
        );
    }
    Some(serde_json::Value::Object(metadata))
}

/// Claude Code session file watcher.
///
/// This watcher monitors a Claude Code session file (JSONL format) and emits
/// [`SessionFileEvent`]s as new entries are written by the Claude Code CLI.
///
/// # Implementation Details
///
/// The watcher uses polling-based file monitoring because:
/// 1. It works reliably across all platforms
/// 2. Claude Code writes are typically infrequent and batched
/// 3. Polling avoids inotify/FSEvents complexity for cross-platform support
///
/// The watcher tracks the current file position and only reads new content.
/// It handles file truncation (unusual but possible) by resetting to the
/// beginning of the file.
#[derive(Debug)]
pub struct ClaudeCodeSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Current byte offset in the file
    offset: Arc<AtomicU64>,
    /// How many parsed records the causal gate is still holding for a parent
    /// that has not arrived. Shared with the watch loop so `is_caught_up`
    /// reports "drained" only once the gate is empty too.
    held_records: Arc<AtomicUsize>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    /// Whether the file is read once as a complete file
    /// ([`SessionFileWatcher::prepare_complete_read`]): the causal gate then
    /// knows every `uuid` in the file and never releases by time.
    complete_read: bool,
    /// A pause before every read after the first, for the tests that show a
    /// one-shot read does not depend on how fast the watcher runs (a starved
    /// watcher on a loaded host). Always zero outside those tests.
    read_pause: Duration,
    /// How the watch loop waits at the end of the file for more
    /// ([`SessionFileWatcher::set_tail_wake`]).
    tail_wake: TailWake,
    /// Shutdown signal sender (used to stop the background task)
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl ClaudeCodeSessionWatcher {
    /// Whether `event` is the copy of a record Claude Code wrote again, whose
    /// first copy was already converted (the watch reads each record once). It
    /// keeps the copy's raw line, so a reader of raw lines must skip it to
    /// read each record once.
    pub fn is_record_written_again(event: &SessionFileEvent) -> bool {
        matches!(
            &event.entry_type,
            SessionEntryType::Unknown { description } if description == RECORD_WRITTEN_AGAIN
        )
    }

    /// Create a new Claude Code session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the session JSONL file to watch
    ///
    /// # Note
    ///
    /// The file does not need to exist when the watcher is created. The
    /// watcher will wait for the file to be created if it doesn't exist.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            held_records: Arc::new(AtomicUsize::new(0)),
            parse_failures: EntryParseFailures::new(),
            complete_read: false,
            read_pause: Duration::ZERO,
            tail_wake: TailWake::polling(),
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

    /// Parse a Claude session record that holds exactly one event, discarding
    /// its thread position.
    ///
    /// Kept for the tests that only assert the lowered event of a one-block
    /// record. The watch loop always goes through [`Self::parse_record`],
    /// because a record can hold several events and the causal gate needs
    /// the `parentUuid` thread.
    #[cfg(test)]
    fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<SessionFileEvent> {
        self.parse_record(line_offset, json_line).map(|(mut events, _, _)| {
            assert_eq!(events.len(), 1, "a one-event record: {events:?}");
            events.remove(0)
        })
    }

    /// Parse a record into its events, in block order, and also return its
    /// `(uuid, parentUuid)` thread position.
    ///
    /// A record can hold several content blocks, and each becomes an event
    /// ([`Self::convert_entry_types`]); they share the record's offset and
    /// are numbered by [`SessionFileEvent::record_part`].
    ///
    /// The lineage is what [`ParentChainGate`] needs to restore causal order
    /// when Claude Code writes a turn's batches out of order. It is
    /// deliberately NOT carried on [`SessionFileEvent`]: nothing downstream of
    /// the watcher consumes `parentUuid`, and the gate resolves the ordering
    /// before anything is forwarded. Empty strings become `None` — the fields
    /// default to `""` when a record (an `ai-title` or `mode` row, say) has no
    /// identity in the thread at all.
    fn parse_record(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<(Vec<SessionFileEvent>, Option<String>, Option<String>)> {
        let entry: ClaudeSessionEntry =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse ClaudeSessionEntry: {}", e),
            })?;

        let mut events = Vec::new();
        for entry_type in self.convert_entry_types(&entry, json_line) {
            let event_id = format!("claude-{}", Uuid::new_v4());
            let mut event =
                SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::ClaudeCode);
            event.raw_json = Some(json_line.to_string());

            // Detect sub-agent activity: entries with isSidechain=true are from
            // sub-agent conversations spawned by the Task tool. Tag them with the
            // sub-agent ID derived from the entry's uuid lineage.
            if entry.is_sidechain {
                // The sub-agent ID is the parentUuid of the sidechain branch.
                // This links the sub-agent events back to the Task tool_use that spawned them.
                if let Some(ref parent) = entry.parent_uuid {
                    event.sub_agent_id = Some(parent.clone());
                }
            }

            // Also detect Task tool_use entries — these mark the START of a sub-agent.
            if let SessionEntryType::ToolUse {
                ref tool_name,
                ref tool_id,
                ..
            } = event.entry_type
            {
                if tool_name == "Task" {
                    if let Some(id) = tool_id {
                        event.sub_agent_id = Some(id.clone());
                    }
                }
            }
            events.push(event);
        }
        super::number_record_parts(&mut events);

        let non_empty = |value: String| (!value.is_empty()).then_some(value);
        let uuid = non_empty(entry.uuid);
        let parent = entry.parent_uuid.and_then(non_empty);
        Ok((events, uuid, parent))
    }

    /// [`Self::parse_record`] for the watch loop, which converts a record
    /// Claude Code wrote again only once.
    ///
    /// Claude Code 2.1 sometimes appends a record it already wrote, whole (the
    /// same `uuid` and `parentUuid`), far after the first copy. It keys a
    /// transcript's messages by `uuid` when it loads one, so the copy is the
    /// same message, already converted at its first place. `converted` holds
    /// every record this watch has read or skipped (the prefix a watch from
    /// an offset or from the end does not read converted earlier). A record
    /// identical to one already there ([`ClaudeRecordsSeen::is_copy`]: the
    /// same line, so the same `uuid` and content) converts to one `Unknown`
    /// event that keeps its raw line, as the records this reader
    /// does not convert by design do ([`Self::ignored_reason`],
    /// [`IgnoredRecordReason::DuplicateRecord`]). The copy is no link of the
    /// `parentUuid` chain (its first copy is), so it is returned without a
    /// thread position and the causal gate passes it in file order
    /// (`specs/Native-Session-Migration.md` R2, "A record written again").
    fn parse_record_once(
        &self,
        line_offset: u64,
        json_line: &str,
        converted: &mut ClaudeRecordsSeen,
    ) -> SessionWatcherResult<(Vec<SessionFileEvent>, Option<String>, Option<String>)> {
        let (events, uuid, parent) = self.parse_record(line_offset, json_line)?;
        let Some(id) = &uuid else {
            return Ok((events, uuid, parent));
        };
        if !converted.is_copy(id, json_line) {
            return Ok((events, uuid, parent));
        }
        let mut copy = SessionFileEvent::new(
            format!("claude-{}", Uuid::new_v4()),
            SessionEntryType::Unknown {
                description: RECORD_WRITTEN_AGAIN.to_string(),
            },
            line_offset,
            AgentType::ClaudeCode,
        );
        copy.raw_json = Some(json_line.to_string());
        Ok((vec![copy], None, None))
    }

    /// Convert a record into the events of its content, in block order.
    ///
    /// A `pr-link` record becomes a metadata-only `SessionHeader`
    /// ([`pr_link_metadata`]). Every other record is handed on as one
    /// `Unknown` event that keeps its raw line (`json_line`): the session
    /// metadata, logs and injected context that [`Self::ignored_reason`]
    /// names, and the record types this reader does not know.
    fn convert_entry_types(
        &self,
        entry: &ClaudeSessionEntry,
        json_line: &str,
    ) -> Vec<SessionEntryType> {
        match entry.entry_type.as_str() {
            "user" => self.convert_user_entry(entry),
            "assistant" => self.convert_assistant_entry(entry),
            "pr-link" => {
                match serde_json::from_str(json_line).ok().as_ref().and_then(pr_link_metadata) {
                    Some(metadata) => vec![SessionEntryType::SessionHeader {
                        session_id: String::new(),
                        cwd: String::new(),
                        metadata,
                    }],
                    None => vec![SessionEntryType::Unknown {
                        description: "Claude Code pr-link without a PR URL".to_string(),
                    }],
                }
            }
            "attachment" => match queued_command_prompt(entry.attachment.as_ref()) {
                Some(content) => vec![SessionEntryType::UserMessage { content }],
                None => vec![SessionEntryType::Unknown {
                    description: format!(
                        "Claude Code attachment: {}",
                        attachment_type(entry.attachment.as_ref()).unwrap_or("<untyped>")
                    ),
                }],
            },
            _ => vec![SessionEntryType::Unknown {
                description: format!("Unknown entry type: {}", entry.entry_type),
            }],
        }
    }

    /// Why this reader deliberately does not convert `record`, one parsed
    /// transcript line read in order after the lines `read` has seen, or
    /// `None` when it converts the record or does not know its type. `line`
    /// is the record's text. A record identical to an earlier record of the
    /// file ([`ClaudeRecordsSeen::is_copy`]) is a copy Claude Code wrote
    /// again ([`IgnoredRecordReason::DuplicateRecord`]); the import
    /// audit keeps one [`ClaudeRecordsSeen`] per file for this.
    ///
    /// The decisions, and the evidence for each, are in
    /// `docs/research/Claude-Session-File-Format.md` § "Records not converted
    /// by design". A record of a type or an attachment kind not listed there
    /// gets no reason, so that the import audit counts it as `unknown`
    /// until it is decided. A record the reader converts never gets one.
    pub fn ignored_reason_in_order(
        read: &mut ClaudeRecordsSeen,
        line: &str,
        record: &serde_json::Value,
    ) -> Option<IgnoredRecordReason> {
        let uuid = record.get("uuid").and_then(serde_json::Value::as_str).unwrap_or_default();
        if read.is_copy(uuid, line) {
            return Some(IgnoredRecordReason::DuplicateRecord);
        }
        Self::ignored_reason(record)
    }

    /// Why this reader deliberately does not convert `record`, judged on the
    /// record alone; see [`Self::ignored_reason_in_order`], which also knows
    /// the records before it.
    pub fn ignored_reason(record: &serde_json::Value) -> Option<IgnoredRecordReason> {
        use IgnoredRecordReason as Reason;
        let record_type = record.get("type").and_then(serde_json::Value::as_str)?;
        match record_type {
            "user" => {
                // Only a message whose blocks are all images (or that has no
                // block at all) is known to hold no text; any other block
                // the reader skips may be a new kind of content.
                let blocks = record.pointer("/message/content")?.as_array()?;
                blocks
                    .iter()
                    .all(|block| {
                        block.get("type").and_then(serde_json::Value::as_str) == Some("image")
                    })
                    .then_some(Reason::EmptyContent)
            }
            "attachment" => {
                let attachment = record.get("attachment");
                let kind = attachment_type(attachment)?;
                if kind == "queued_command" {
                    return queued_command_prompt(attachment)
                        .is_none()
                        .then_some(Reason::EmptyContent);
                }
                CLAUDE_IGNORED_ATTACHMENTS
                    .iter()
                    .find(|(name, _)| *name == kind)
                    .map(|(_, reason)| *reason)
            }
            "system" => {
                let subtype = record.get("subtype").and_then(serde_json::Value::as_str)?;
                CLAUDE_UI_NOTICE_SUBTYPES.contains(&subtype).then_some(Reason::UiNotice)
            }
            // A PR link converts (`pr_link_metadata`); one without a URL has
            // nothing to carry and is session metadata like the rest.
            "pr-link" => pr_link_metadata(record).is_none().then_some(Reason::SessionMetadata),
            _ => CLAUDE_IGNORED_RECORD_TYPES
                .iter()
                .find(|(name, _)| *name == record_type)
                .map(|(_, reason)| *reason),
        }
    }

    /// The `uuid` of the assistant record that held the call a `user`
    /// record's tool results answer: its `sourceToolAssistantUUID`, which
    /// Claude Code 2.1.170 and later write on every tool-result record.
    /// `None` for any other record, or one without it.
    ///
    /// A conversion uses it to say where the call of a result it cannot pair
    /// is (`specs/Native-Session-Migration.md` R2, "Results without their
    /// call"; `docs/research/Claude-Session-File-Format.md`, "Tool results
    /// and their calls"): when the named record is not in the file, the call
    /// is outside it.
    pub fn call_record_uuid(record: &serde_json::Value) -> Option<&str> {
        if record.get("type").and_then(serde_json::Value::as_str) != Some("user") {
            return None;
        }
        record
            .get("sourceToolAssistantUUID")
            .and_then(serde_json::Value::as_str)
            .filter(|uuid| !uuid.is_empty())
    }

    /// Every non-empty record `uuid` of the complete transcript at
    /// `session_path`, whether or not its record converts to an event.
    ///
    /// The set is returned only when it is provably every record's: a read
    /// error, a line that is not JSON, or a last line without its newline
    /// (a record that may be a call's, unreadable here) is an error, not a
    /// partial set, so that a caller never concludes from it that a record
    /// is absent from the file.
    pub async fn transcript_record_uuids(session_path: &Path) -> std::io::Result<HashSet<String>> {
        let mut uuids = HashSet::new();
        let scan = Self::collect_record_uuids(session_path, None, &mut uuids, None).await?;
        if scan.unparsed_lines > 0 || scan.trailing_partial_line {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{} line(s) are not JSON{}, so the file's record IDs are not all known",
                    scan.unparsed_lines,
                    if scan.trailing_partial_line {
                        " and the last line has no newline"
                    } else {
                        ""
                    }
                ),
            ));
        }
        Ok(uuids)
    }

    /// The events of a record's content blocks, in block order (FSA2 round
    /// C2; `docs/research/Claude-Session-File-Format.md`, "Records with
    /// several content blocks").
    ///
    /// Every `tool_use` and every `tool_result` is an event of its own.
    /// Adjacent `text` blocks join into one message, and so do adjacent
    /// thinking blocks, as they read in Claude Code. A thinking block with no
    /// text (Claude Code 2.1 redacts most of them, keeping only the
    /// signature) is no event, nor is a block of a kind the reader does not
    /// know (an image, say). `text` is what a text block becomes: a user
    /// message in a user record, an agent message in an assistant record.
    fn convert_blocks(
        blocks: &[ClaudeContentBlock],
        text: fn(String) -> SessionEntryType,
    ) -> Vec<SessionEntryType> {
        // The text or thinking run being joined, and whether it is thinking.
        let mut run: Option<(bool, Vec<&str>)> = None;
        let mut events = Vec::new();
        let flush = |run: &mut Option<(bool, Vec<&str>)>, events: &mut Vec<SessionEntryType>| {
            if let Some((is_thinking, parts)) = run.take() {
                let content = parts.join("\n");
                events.push(if is_thinking {
                    SessionEntryType::AgentMessage {
                        content,
                        is_thinking: true,
                    }
                } else {
                    text(content)
                });
            }
        };
        for block in blocks {
            let (is_thinking, part) = match block {
                ClaudeContentBlock::Text { text } => (false, text.as_str()),
                ClaudeContentBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                    (true, thinking.as_str())
                }
                ClaudeContentBlock::Thinking { .. } | ClaudeContentBlock::Unknown => continue,
                ClaudeContentBlock::ToolUse { id, name, input } => {
                    flush(&mut run, &mut events);
                    events.push(SessionEntryType::ToolUse {
                        tool_name: name.clone(),
                        tool_id: Some(id.clone()),
                        args: input.clone(),
                    });
                    continue;
                }
                ClaudeContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    flush(&mut run, &mut events);
                    events.push(SessionEntryType::ToolResult {
                        tool_id: tool_use_id.clone(),
                        content: content.clone(),
                        is_error: *is_error,
                    });
                    continue;
                }
            };
            match &mut run {
                Some((kind, parts)) if *kind == is_thinking => parts.push(part),
                _ => {
                    flush(&mut run, &mut events);
                    run = Some((is_thinking, vec![part]));
                }
            }
        }
        flush(&mut run, &mut events);
        events
    }

    /// Convert a user-type entry: its text, its tool results.
    fn convert_user_entry(&self, entry: &ClaudeSessionEntry) -> Vec<SessionEntryType> {
        match &entry.message.content {
            ClaudeContent::Text(text) => vec![SessionEntryType::UserMessage {
                content: text.clone(),
            }],
            ClaudeContent::Blocks(blocks) => {
                let events = Self::convert_blocks(blocks, |content| {
                    SessionEntryType::UserMessage { content }
                });
                if events.is_empty() {
                    vec![SessionEntryType::Unknown {
                        description: "User entry with unknown block types".to_string(),
                    }]
                } else {
                    events
                }
            }
        }
    }

    /// Convert an assistant-type entry: its thinking, text and tool calls.
    fn convert_assistant_entry(&self, entry: &ClaudeSessionEntry) -> Vec<SessionEntryType> {
        match &entry.message.content {
            ClaudeContent::Text(text) => vec![SessionEntryType::AgentMessage {
                content: text.clone(),
                is_thinking: false,
            }],
            ClaudeContent::Blocks(blocks) => {
                let events =
                    Self::convert_blocks(blocks, |content| SessionEntryType::AgentMessage {
                        content,
                        is_thinking: false,
                    });
                if events.is_empty() {
                    // A record with nothing to show (only a redacted thinking
                    // block, say) is still the assistant's turn: an empty
                    // message, as before multi-block records were read.
                    vec![SessionEntryType::AgentMessage {
                        content: String::new(),
                        is_thinking: false,
                    }]
                } else {
                    events
                }
            }
        }
    }

    /// Seed a [`ParentChainGate`] with every `uuid` in `[0, end)`.
    ///
    /// A `start_from_end` watcher never forwards the prefix, but the first
    /// records it DOES forward thread onto it. Without this the gate would
    /// hold the entire tail until the hold limit expired on every record.
    ///
    /// The same `uuid`s go into `converted`: those records converted before
    /// this watch, so a copy of one appended later converts to nothing new
    /// ([`Self::parse_record_once`]).
    async fn seed_gate_from_prefix(
        session_path: &Path,
        end: u64,
        gate: &mut ParentChainGate,
        converted: &mut ClaudeRecordsSeen,
    ) {
        if end == 0 {
            return;
        }
        let mut uuids = HashSet::new();
        if let Err(error) =
            Self::collect_record_uuids(session_path, Some(end), &mut uuids, Some(converted)).await
        {
            warn!(
                "ClaudeCodeSessionWatcher: Error collecting record uuids from {}: {}",
                session_path.display(),
                error
            );
        }
        for uuid in uuids {
            gate.mark_seen(uuid);
        }
    }

    /// Every non-empty `uuid` among the complete records of `session_path`,
    /// up to byte `end` (the whole file when `None`).
    ///
    /// A line that is not valid JSON contributes nothing; the watch loop
    /// counts it as a parse failure when it reaches it. A read error ends the
    /// scan early with a warning: the set is then smaller, which can only make
    /// a record pass the gate in file order instead of causal order.
    async fn record_uuids(session_path: &Path, end: Option<u64>) -> HashSet<String> {
        let mut uuids = HashSet::new();
        if let Err(error) = Self::collect_record_uuids(session_path, end, &mut uuids, None).await {
            warn!(
                "ClaudeCodeSessionWatcher: Error collecting record uuids from {}: {}",
                session_path.display(),
                error
            );
        }
        uuids
    }

    /// Add to `uuids` every non-empty `uuid` among the complete records of
    /// `session_path` up to byte `end`, stopping at the first I/O error,
    /// which it returns (the set then holds what was read before it). Also
    /// says which lines it could not read a `uuid` from at all. With `seen`,
    /// also notes each such record there, as read.
    async fn collect_record_uuids(
        session_path: &Path,
        end: Option<u64>,
        uuids: &mut HashSet<String>,
        mut seen: Option<&mut ClaudeRecordsSeen>,
    ) -> std::io::Result<RecordUuidScan> {
        let mut scan = RecordUuidScan::default();
        let mut file = open_session_file_async(session_path).await?;
        let mut parser = IncrementalJsonlParser::new(0);
        let mut buffer = vec![0u8; 64 * 1024];
        let mut remaining = end.unwrap_or(u64::MAX);
        while remaining > 0 {
            let want = buffer.len().min(usize::try_from(remaining).unwrap_or(usize::MAX));
            let read = file.read(&mut buffer[..want]).await?;
            if read == 0 {
                break;
            }
            remaining -= read as u64;
            for (_, line) in parser.parse_new_content(&buffer[..read]) {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                    scan.unparsed_lines += 1;
                    continue;
                };
                if let Some(uuid) = value.get("uuid").and_then(|value| value.as_str()) {
                    if !uuid.is_empty() {
                        if let Some(seen) = seen.as_deref_mut() {
                            seen.is_copy(uuid, &line);
                        }
                        uuids.insert(uuid.to_string());
                    }
                }
            }
        }
        scan.trailing_partial_line = parser.has_partial_line();
        Ok(scan)
    }

    /// Hand a batch of released events to the channel.
    ///
    /// Returns `false` once the receiver is gone, which ends the watch loop.
    async fn send_released(
        event_tx: &mpsc::Sender<SessionFileEvent>,
        released: Vec<SessionFileEvent>,
    ) -> bool {
        for event in released {
            if event_tx.send(event).await.is_err() {
                debug!("ClaudeCodeSessionWatcher: Event channel closed");
                return false;
            }
        }
        true
    }

    /// A handle that shares this watcher's path and counters, for the watch
    /// loop running in a background task.
    fn shared_handle(&self) -> Self {
        Self {
            session_path: self.session_path.clone(),
            running: Arc::clone(&self.running),
            offset: Arc::clone(&self.offset),
            held_records: Arc::clone(&self.held_records),
            parse_failures: Arc::clone(&self.parse_failures),
            complete_read: self.complete_read,
            read_pause: self.read_pause,
            tail_wake: self.tail_wake.clone(),
            shutdown_tx: None,
        }
    }

    /// Watch the file and emit events on the channel.
    ///
    /// This is the main loop that runs in a background task.
    ///
    /// `watcher` is a handle sharing the owning watcher's path and counters
    /// (built by [`Self::shared_handle`]).
    async fn watch_loop(
        watcher: ClaudeCodeSessionWatcher,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start: WatchStart,
    ) {
        let session_path = watcher.session_path.clone();
        let running = Arc::clone(&watcher.running);
        let offset = Arc::clone(&watcher.offset);
        let held_records = Arc::clone(&watcher.held_records);
        let parse_failures = Arc::clone(&watcher.parse_failures);

        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(Arc::clone(&parse_failures), "ClaudeCodeSessionWatcher");
        let mut buffer = vec![0u8; 8192]; // Read buffer
        // Claude Code can write a turn's post-response batch before its
        // pre-response batch under load. Forwarding in file order would then
        // publish the answer before the prompt; the gate restores the order
        // the `parentUuid` chain still records.
        let mut gate = ParentChainGate::new();
        // Every record `uuid` this watch has converted (or that converted
        // before it, for a watch that skips a prefix): a record Claude Code
        // writes again converts once ([`Self::parse_record_once`]).
        let mut converted = ClaudeRecordsSeen::default();

        // Wait for file to exist or be created
        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                debug!("ClaudeCodeSessionWatcher: Shutdown requested before file found");
                return;
            }

            // Check for shutdown signal
            if shutdown_rx.try_recv().is_ok() {
                debug!("ClaudeCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            match open_session_file_async(&session_path).await {
                Ok(f) => {
                    break f;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "ClaudeCodeSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    watcher.tail_wake.wait().await;
                }
                Err(e) => {
                    warn!(
                        "ClaudeCodeSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        // A watch from a given offset leaves every byte before it unread, and
        // the gate learns the `uuid`s of that prefix, as for a watch from the
        // end: the first appended records thread onto it.
        if let WatchStart::Offset(start_offset) = start {
            match file.seek(SeekFrom::Start(start_offset)).await {
                Ok(pos) => {
                    offset.store(pos, Ordering::Relaxed);
                    parser.reset(pos);
                    Self::seed_gate_from_prefix(&session_path, pos, &mut gate, &mut converted)
                        .await;
                    debug!("ClaudeCodeSessionWatcher: Starting at offset {}", pos);
                }
                Err(e) => {
                    // Never fall back to another position: the prefix is not
                    // this watch's to read.
                    warn!(
                        "ClaudeCodeSessionWatcher: Error seeking to offset {} in {}: {}",
                        start_offset,
                        session_path.display(),
                        e
                    );
                    running.store(false, Ordering::Relaxed);
                    return;
                }
            }
        } else if start == WatchStart::End {
            match file.seek(SeekFrom::End(0)).await {
                Ok(pos) => {
                    offset.store(pos, Ordering::Relaxed);
                    parser.reset(pos);
                    Self::seed_gate_from_prefix(&session_path, pos, &mut gate, &mut converted)
                        .await;
                    debug!(
                        "ClaudeCodeSessionWatcher: Starting from end at offset {}",
                        pos
                    );
                }
                Err(e) => {
                    warn!(
                        "ClaudeCodeSessionWatcher: Error seeking to end: {} - {}",
                        session_path.display(),
                        e
                    );
                }
            }
        } else if watcher.complete_read {
            // A complete file: the gate learns which parents it will ever see,
            // so a record whose parent is in another file passes in file order
            // at once, and nothing is released by the clock.
            gate =
                ParentChainGate::for_complete_file(Self::record_uuids(&session_path, None).await);
        }

        // Main watch loop
        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("ClaudeCodeSessionWatcher: Shutdown requested");
                // Never drop a held record on the floor: a parent that will
                // now never arrive must not cost us its children.
                let released = gate.drain();
                held_records.store(gate.held_count(), Ordering::Relaxed);
                Self::send_released(&event_tx, released).await;
                return;
            }

            // Check for shutdown signal
            if shutdown_rx.try_recv().is_ok() {
                debug!("ClaudeCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                let released = gate.drain();
                held_records.store(gate.held_count(), Ordering::Relaxed);
                Self::send_released(&event_tx, released).await;
                return;
            }

            // Bound the wait on every tick, EOF ticks included: a record whose
            // parent lives in another file (a resumed or forked session, or a
            // compaction root) would otherwise be held forever. A complete
            // read needs no bound: its gate does not hold such a record, and
            // whatever else it holds is drained when the reader stops it.
            if !watcher.complete_read {
                let expired = gate.release_expired(Instant::now());
                held_records.store(gate.held_count(), Ordering::Relaxed);
                if !expired.is_empty() && !Self::send_released(&event_tx, expired).await {
                    running.store(false, Ordering::Relaxed);
                    return;
                }
            }

            // Read new data from file
            let current_offset = offset.load(Ordering::Relaxed);
            if current_offset > 0 && !watcher.read_pause.is_zero() {
                tokio::time::sleep(watcher.read_pause).await;
            }
            if let Err(e) = file.seek(SeekFrom::Start(current_offset)).await {
                warn!(
                    "ClaudeCodeSessionWatcher: Error seeking: {} - {}",
                    session_path.display(),
                    e
                );
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    // The path may now name a replacement inode even though the
                    // descriptor we opened remains at EOF on the old file.
                    // Resynchronize before sleeping so an initial prompt written
                    // by atomic replacement is not lost permanently.
                    match reopen_session_file_if_size_changed(&session_path, &file, current_offset)
                        .await
                    {
                        Ok(Some((reopened, resume_offset))) => {
                            file = reopened;
                            offset.store(resume_offset, Ordering::Relaxed);
                            parser.reset(resume_offset);
                            debug!(
                                "ClaudeCodeSessionWatcher: Reopened changed session file at offset {}",
                                resume_offset
                            );
                            continue;
                        }
                        Ok(None) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => warn!(
                            "ClaudeCodeSessionWatcher: Error checking session file at EOF: {} - {}",
                            session_path.display(),
                            error
                        ),
                    }
                    // A record held for a parent is released by the clock
                    // ([`ParentChainGate::release_expired`]) at the top of
                    // the loop: while one is held the wait is a poll.
                    if gate.held_count() > 0 {
                        watcher.tail_wake.wait_at_most(DEFAULT_POLL_INTERVAL).await;
                    } else {
                        watcher.tail_wake.wait().await;
                    }
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    trace!(
                        "ClaudeCodeSessionWatcher: Read {} bytes at offset {}",
                        bytes_read, current_offset
                    );

                    // Parse new content
                    let lines = parser.parse_new_content(data);

                    let now = Instant::now();
                    for (line_offset, json_line) in lines {
                        match watcher.parse_record_once(line_offset, &json_line, &mut converted) {
                            Ok((events, uuid, parent)) => {
                                // A record's events pass the gate together.
                                let released =
                                    gate.admit_record(line_offset, events, uuid, parent, now);
                                held_records.store(gate.held_count(), Ordering::Relaxed);
                                if !Self::send_released(&event_tx, released).await {
                                    running.store(false, Ordering::Relaxed);
                                    return;
                                }
                            }
                            Err(e) => {
                                parse_failures.record(
                                    "ClaudeCodeSessionWatcher",
                                    Some(line_offset),
                                    &e,
                                );
                            }
                        }
                    }

                    // Update offset
                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!(
                        "ClaudeCodeSessionWatcher: Error reading file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    // Check if file was truncated or replaced
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("ClaudeCodeSessionWatcher: File truncated, resetting to start");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

                            // Reopen the file
                            match open_session_file_async(&session_path).await {
                                Ok(f) => file = f,
                                Err(e) => {
                                    warn!("ClaudeCodeSessionWatcher: Error reopening file: {}", e);
                                }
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
impl Drop for ClaudeCodeSessionWatcher {
    fn drop(&mut self) {
        if self.shutdown_tx.is_some() {
            self.tail_wake.interrupt();
        }
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for ClaudeCodeSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::ClaudeCode
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        self.start_at(if start_from_end {
            WatchStart::End
        } else {
            WatchStart::Beginning
        })
        .await
    }

    async fn start_at(
        &mut self,
        start: WatchStart,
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
        if let WatchStart::Offset(start_offset) = start {
            // Progress is measured from the offset at once, before the task
            // has seeked: nothing before it is this watch's to read.
            self.offset.store(start_offset, Ordering::Relaxed);
        }

        let watcher = self.shared_handle();

        tokio::spawn(async move {
            Self::watch_loop(watcher, event_tx, shutdown_rx, start).await;
        });

        debug!(
            "ClaudeCodeSessionWatcher: Started watching {}",
            self.session_path.display()
        );
        Ok(event_rx)
    }

    async fn stop(&mut self) -> SessionWatcherResult<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(());
        }

        self.running.store(false, Ordering::Relaxed);

        // Send shutdown signal
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()).await;
        }
        self.tail_wake.interrupt();

        debug!(
            "ClaudeCodeSessionWatcher: Stopped watching {}",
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

    /// Bytes consumed is not enough for this watcher: a record whose parent
    /// has not arrived is read but not yet forwarded, so the watcher is not
    /// caught up while the causal gate holds something. A consumer ending the
    /// watch waits on [`SessionFileWatcher::has_read_to_end`] instead and
    /// drains what `stop` releases ([`super::stop_and_drain`]).
    fn is_caught_up(&self) -> bool {
        if self.held_records.load(Ordering::Relaxed) > 0 {
            return false;
        }
        byte_offset_reached_end(self.session_path(), self.current_offset())
    }

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }

    fn set_tail_wake(&mut self, wake: TailWake) {
        self.tail_wake = wake;
    }

    /// Every byte has been parsed, whatever the causal gate still holds:
    /// stopping the watcher drains the gate into the channel.
    fn has_read_to_end(&self) -> bool {
        byte_offset_reached_end(self.session_path(), self.current_offset())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Duration, timeout};

    /// Helper to create a valid Claude session entry JSON line.
    fn make_user_message(content: &str, parent_uuid: Option<&str>) -> String {
        let parent_json = match parent_uuid {
            Some(uuid) => format!("\"{}\"", uuid),
            None => "null".to_string(),
        };
        let uuid = Uuid::new_v4().to_string();
        format!(
            r#"{{"parentUuid":{},"isSidechain":false,"userType":"external","cwd":"/workspace","sessionId":"test-session","version":"2.0.15","type":"user","message":{{"role":"user","content":"{}"}},"uuid":"{}","timestamp":"2025-01-15T12:00:00.000Z"}}"#,
            parent_json, content, uuid
        )
    }

    fn make_assistant_message(content: &str, parent_uuid: &str) -> String {
        let uuid = Uuid::new_v4().to_string();
        format!(
            r#"{{"parentUuid":"{}","isSidechain":false,"userType":"external","cwd":"/workspace","sessionId":"test-session","version":"2.0.15","type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{}"}}],"id":"msg_123","type":"message"}},"uuid":"{}","timestamp":"2025-01-15T12:00:01.000Z"}}"#,
            parent_uuid, content, uuid
        )
    }

    fn make_tool_use(tool_name: &str, tool_id: &str, parent_uuid: &str) -> String {
        let uuid = Uuid::new_v4().to_string();
        format!(
            r#"{{"parentUuid":"{}","isSidechain":false,"userType":"external","cwd":"/workspace","sessionId":"test-session","version":"2.0.15","type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{}","name":"{}","input":{{"path":"test.txt"}}}}],"id":"msg_456","type":"message"}},"uuid":"{}","timestamp":"2025-01-15T12:00:02.000Z"}}"#,
            parent_uuid, tool_id, tool_name, uuid
        )
    }

    /// The `uuid` a generated fixture entry carries, so the next entry can be
    /// threaded onto it. A real Claude transcript is a `parentUuid` chain, and
    /// [`ParentChainGate`] holds a record whose parent it has never seen, so a
    /// fixture with invented parents is not a transcript the watcher can order.
    fn entry_uuid(json: &str) -> String {
        serde_json::from_str::<serde_json::Value>(json).expect("fixture entry is JSON")["uuid"]
            .as_str()
            .expect("fixture entry carries a uuid")
            .to_string()
    }

    fn make_tool_result(tool_use_id: &str, content: &str, parent_uuid: &str) -> String {
        let uuid = Uuid::new_v4().to_string();
        format!(
            r#"{{"parentUuid":"{}","isSidechain":false,"userType":"external","cwd":"/workspace","sessionId":"test-session","version":"2.0.15","type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{}","content":"{}","is_error":false}}]}},"uuid":"{}","timestamp":"2025-01-15T12:00:03.000Z"}}"#,
            parent_uuid, tool_use_id, content, uuid
        )
    }

    // ========================================================================
    // Basic Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/test-session.jsonl");
        let watcher = ClaudeCodeSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::ClaudeCode);
        assert!(!watcher.is_running());
        assert_eq!(watcher.current_offset(), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_user_message() {
        let watcher = ClaudeCodeSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_user_message("Hello, Claude!", None);

        let event = watcher.parse_entry(0, &json).expect("Should parse");

        assert_eq!(event.agent_type, AgentType::ClaudeCode);
        assert!(event.raw_json.is_some());

        match event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, Claude!");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_assistant_message() {
        let watcher = ClaudeCodeSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_assistant_message("I'll help you with that.", "parent-uuid");

        let event = watcher.parse_entry(100, &json).expect("Should parse");

        assert_eq!(event.file_offset, 100);
        match event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "I'll help you with that.");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }
    }

    /// FSA2 round C2: how a record's blocks become events. Redacted thinking
    /// (no text) is no event, and does not split the text around it;
    /// non-empty thinking is a thinking message; adjacent runs of one kind
    /// join; a call or a result ends a run. A record left with no event keeps
    /// its old shape: an empty agent message, or an unknown user entry. The
    /// events share the record's offset and are numbered in order.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_record_block_edge_cases() {
        let watcher = ClaudeCodeSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let record = |kind: &str, content: serde_json::Value| {
            serde_json::json!({
                "type": kind, "uuid": "u", "parentUuid": "p",
                "message": {"role": kind, "content": content},
            })
            .to_string()
        };
        let lowered = |json: &str| -> Vec<(u64, u32, String)> {
            let (events, uuid, parent) = watcher.parse_record(40, json).expect("Should parse");
            assert_eq!((uuid.as_deref(), parent.as_deref()), (Some("u"), Some("p")));
            events
                .into_iter()
                .map(|event| {
                    let label = match event.entry_type {
                        SessionEntryType::AgentMessage {
                            content,
                            is_thinking,
                        } => format!("{}:{content}", if is_thinking { "think" } else { "say" }),
                        SessionEntryType::UserMessage { content } => format!("user:{content}"),
                        SessionEntryType::ToolUse { tool_id, .. } => {
                            format!("call:{}", tool_id.unwrap_or_default())
                        }
                        SessionEntryType::ToolResult {
                            tool_id, is_error, ..
                        } => format!("result:{tool_id}:{is_error}"),
                        SessionEntryType::Unknown { .. } => "unknown".to_string(),
                        other => format!("{other:?}"),
                    };
                    (event.file_offset, event.record_part, label)
                })
                .collect()
        };
        let labels = |json: &str| -> Vec<String> {
            let events = lowered(json);
            for (part, (offset, record_part, _)) in events.iter().enumerate() {
                assert_eq!((*offset, *record_part), (40, part as u32), "{events:?}");
            }
            events.into_iter().map(|(_, _, label)| label).collect()
        };

        assert_eq!(
            labels(&record(
                "assistant",
                serde_json::json!([
                    {"type": "thinking", "thinking": "", "signature": "s"},
                    {"type": "text", "text": "a"},
                    {"type": "thinking", "thinking": "", "signature": "s"},
                    {"type": "text", "text": "b"},
                    {"type": "thinking", "thinking": "one"},
                    {"type": "thinking", "thinking": "two"},
                    {"type": "tool_use", "id": "t1", "name": "Read", "input": {}},
                    {"type": "text", "text": "c"},
                    {"type": "image", "source": {}},
                    {"type": "tool_use", "id": "t2", "name": "Read", "input": {}},
                ]),
            )),
            ["say:a\nb", "think:one\ntwo", "call:t1", "say:c", "call:t2"]
        );
        assert_eq!(
            labels(&record(
                "assistant",
                serde_json::json!([{"type": "thinking", "thinking": "", "signature": "s"}]),
            )),
            ["say:"]
        );
        assert_eq!(
            labels(&record(
                "user",
                serde_json::json!([
                    {"type": "tool_result", "tool_use_id": "t1", "content": "x"},
                    {"type": "tool_result", "tool_use_id": "t2", "content": "y", "is_error": true},
                    {"type": "text", "text": "next"},
                ]),
            )),
            ["result:t1:false", "result:t2:true", "user:next"]
        );
        assert_eq!(
            labels(&record(
                "user",
                serde_json::json!([{"type": "image", "source": {}}])
            )),
            ["unknown"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tool_use() {
        let watcher = ClaudeCodeSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_use("Read", "toolu_abc123", "parent-uuid");

        let event = watcher.parse_entry(200, &json).expect("Should parse");

        match event.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Read");
                assert_eq!(tool_id, Some("toolu_abc123".to_string()));
                assert!(args.get("path").is_some());
            }
            _ => panic!("Expected ToolUse, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tool_result() {
        let watcher = ClaudeCodeSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_result("toolu_abc123", "File contents here", "parent-uuid");

        let event = watcher.parse_entry(300, &json).expect("Should parse");

        match event.entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "toolu_abc123");
                assert_eq!(content, "File contents here");
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_invalid_json() {
        let watcher = ClaudeCodeSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = "{ invalid json }";

        let result = watcher.parse_entry(0, json);
        assert!(result.is_err());

        match result {
            Err(SessionWatcherError::JsonParse { offset, message }) => {
                assert_eq!(offset, 0);
                assert!(message.contains("Failed to parse"));
            }
            _ => panic!("Expected JsonParse error"),
        }
    }

    // ========================================================================
    // Integration Tests (with actual file I/O)
    // ========================================================================

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_detects_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.jsonl");

        // Create initial file with one entry
        let entry1 = make_user_message("First message", None);
        fs::write(&session_path, format!("{}\n", entry1))
            .await
            .expect("Failed to write initial file");

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        // Wait for initial entry to be detected
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout waiting for first event")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::UserMessage { .. }
        ));

        // Append another entry
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open file for append");

        let entry2 = make_assistant_message("Response", &entry_uuid(&entry1));
        file.write_all(format!("{}\n", entry2).as_bytes())
            .await
            .expect("Failed to append");
        file.flush().await.expect("Failed to flush");

        // Wait for second entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout waiting for second event")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        watcher.stop().await.expect("Failed to stop watcher");
        assert!(!watcher.is_running());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.jsonl");

        // Create file with multiple entries
        let entry1 = make_user_message("Old message 1", None);
        let entry2 = make_assistant_message("Old message 2", &entry_uuid(&entry1));
        fs::write(&session_path, format!("{}\n{}\n", entry1, entry2))
            .await
            .expect("Failed to write initial file");

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());

        // Start from end - should not receive existing entries
        let mut rx = watcher.start(true).await.expect("Failed to start watcher");

        // Give watcher time to start and seek to end
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Append new entry
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open file");

        let entry3 = make_user_message("New message", Some(&entry_uuid(&entry2)));
        file.write_all(format!("{}\n", entry3).as_bytes())
            .await
            .expect("Failed to append");
        file.flush().await.expect("Failed to flush");

        // Should only receive the new entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "New message");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_batched_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.jsonl");

        // Start with empty file
        fs::write(&session_path, "").await.expect("Failed to create file");

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        // Write multiple entries at once, threaded as a real transcript is.
        let first = make_user_message("Message 1", None);
        let second = make_assistant_message("Response 1", &entry_uuid(&first));
        let third = make_user_message("Message 2", Some(&entry_uuid(&second)));
        let fourth = make_assistant_message("Response 2", &entry_uuid(&third));
        let fifth = make_user_message("Message 3", Some(&entry_uuid(&fourth)));
        let entries = [first, second, third, fourth, fifth];

        let content = entries.join("\n") + "\n";
        fs::write(&session_path, content).await.expect("Failed to write");

        // Should receive all entries
        let mut received = 0;
        while received < 5 {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(_)) => received += 1,
                Ok(None) => panic!("Channel closed after {} events", received),
                Err(_) => panic!("Timeout after {} events", received),
            }
        }

        assert_eq!(received, 5);
        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn watcher_reopens_atomically_replaced_placeholder() {
        let temp_dir = TempDir::new().expect("create temp dir");
        let session_path = temp_dir.path().join("session.jsonl");
        let replacement_path = temp_dir.path().join("session.replacement.jsonl");
        fs::write(&session_path, "").await.expect("create placeholder");

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("claude-session-watcher");
        std::fs::create_dir_all(&log_dir).expect("create test log directory");
        let log_path = log_dir.join(format!(
            "watcher-reopens-atomic-replacement-{}.log",
            Uuid::new_v4()
        ));

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("start watcher");

        // Let the watcher open the empty inode before replacing its pathname.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let expected = "Prompt written through replacement";
        let entry = make_user_message(expected, None);
        fs::write(&replacement_path, format!("{entry}\n"))
            .await
            .expect("write replacement");
        fs::remove_file(&session_path).await.expect("remove placeholder");
        fs::rename(&replacement_path, &session_path).await.expect("install replacement");

        let received = timeout(Duration::from_secs(2), rx.recv()).await;
        watcher.stop().await.expect("stop watcher");

        let log_content = format!(
            "session_path={}\nexpected={expected:?}\nreceived={received:?}\n",
            session_path.display()
        );
        std::fs::write(&log_path, log_content).expect("write test log");
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        let event = received.unwrap_or_else(|_| {
            panic!(
                "watcher timed out after atomic replacement; log={} ({} bytes)",
                log_path.display(),
                log_size
            )
        });
        let event = event.unwrap_or_else(|| {
            panic!(
                "watcher channel closed after atomic replacement; log={} ({} bytes)",
                log_path.display(),
                log_size
            )
        });
        match event.entry_type {
            SessionEntryType::UserMessage { content } => assert_eq!(
                content,
                expected,
                "unexpected replacement event; log={} ({} bytes)",
                log_path.display(),
                log_size
            ),
            other => panic!(
                "expected replacement user message, got {other:?}; log={} ({} bytes)",
                log_path.display(),
                log_size
            ),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_waits_for_file() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("nonexistent.jsonl");

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        // Give watcher time to start waiting
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Now create the file with an entry
        let entry = make_user_message("Created after start", None);
        fs::write(&session_path, format!("{}\n", entry))
            .await
            .expect("Failed to write file");

        // Should receive the entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Created after start");
            }
            _ => panic!("Expected UserMessage"),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_stop_and_restart() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.jsonl");

        let entry = make_user_message("Test message", None);
        fs::write(&session_path, format!("{}\n", entry)).await.expect("Failed to write");

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path);

        // Start
        let mut rx1 = watcher.start(false).await.expect("Failed to start");
        assert!(watcher.is_running());

        // Receive entry
        timeout(Duration::from_secs(2), rx1.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        // Stop
        watcher.stop().await.expect("Failed to stop");
        assert!(!watcher.is_running());

        // Restart
        let _ = watcher.start(true).await.expect("Failed to restart");
        assert!(watcher.is_running());

        watcher.stop().await.expect("Failed to stop again");
    }

    // ========================================================================
    // Causal-order tests (`ParentChainGate`)
    // ========================================================================

    /// An `attachment` record: carries a `uuid` and threads the chain, but is
    /// never projected downstream. Skipping these in the gate's `seen` set
    /// would strand the `assistant` record that chains THROUGH them.
    fn make_attachment(kind: &str, parent_uuid: &str) -> String {
        let uuid = Uuid::new_v4().to_string();
        format!(
            r#"{{"parentUuid":"{parent_uuid}","isSidechain":false,"attachment":{{"type":"{kind}"}},"type":"attachment","uuid":"{uuid}","timestamp":"2026-09-29T23:41:28.148Z"}}"#
        )
    }

    /// A `system` record (Claude's `turn_duration` row).
    fn make_system_record(parent_uuid: &str) -> String {
        let uuid = Uuid::new_v4().to_string();
        format!(
            r#"{{"parentUuid":"{parent_uuid}","isSidechain":false,"type":"system","subtype":"turn_duration","durationMs":433,"uuid":"{uuid}","timestamp":"2026-09-29T23:41:28.474Z"}}"#
        )
    }

    /// The 2026-09-30 transcript shape, trimmed.
    ///
    /// Verbatim in structure from
    /// `live-claude-current-session-captured-in-ahr-2669089-*.log`: Claude Code
    /// 2.1.272 flushed the whole POST-response batch (`assistant`, its
    /// `prompt_snapshot` attachment, the `turn_duration` system row) ahead of
    /// the whole PRE-response batch (`file-history-snapshot`, `user`, its
    /// attachment chain ending in the `prompt_snapshot` the assistant points
    /// at). Returns the lines in that inverted FILE order.
    fn inverted_batch_transcript() -> Vec<String> {
        let user = make_user_message("What is 2+2?", None);
        let environment = make_attachment("environment", &entry_uuid(&user));
        let model = make_attachment("model", &entry_uuid(&environment));
        let prompt_snapshot = make_attachment("prompt_snapshot", &entry_uuid(&model));
        let assistant = make_assistant_message("The answer is 4.", &entry_uuid(&prompt_snapshot));
        let turn_snapshot = make_attachment("prompt_snapshot", &entry_uuid(&assistant));
        let turn_duration = make_system_record(&entry_uuid(&turn_snapshot));
        // Records with no identity of their own: Claude writes these around
        // every batch and they must keep flowing straight through.
        let file_history = r#"{"type":"file-history-snapshot","messageId":"x","snapshot":{}}"#;
        vec![
            // post-response batch, first on disk
            assistant,
            turn_snapshot,
            turn_duration,
            // pre-response batch, second on disk
            file_history.to_string(),
            user,
            environment,
            model,
            prompt_snapshot,
        ]
    }

    /// Collect the conversational events the watcher forwards, in order.
    fn conversational_order(events: &[SessionFileEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => Some(format!("user:{content}")),
                SessionEntryType::AgentMessage { content, .. } => {
                    Some(format!("assistant:{content}"))
                }
                _ => None,
            })
            .collect()
    }

    /// The e2e cannot reproduce the inversion on demand; this does.
    ///
    /// Write the whole inverted transcript in ONE write, so the watcher reads
    /// both batches in a single poll and the only thing that can order them is
    /// the `parentUuid` chain.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_watcher_restores_causal_order_when_child_batch_precedes_parent_batch() {
        let temp_dir = TempDir::new().expect("create temp dir");
        let session_path = temp_dir.path().join("session.jsonl");
        let lines = inverted_batch_transcript();
        fs::write(&session_path, lines.join("\n") + "\n")
            .await
            .expect("write transcript");

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("start watcher");

        let mut events = Vec::new();
        while events.len() < lines.len() {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(event)) => events.push(event),
                Ok(None) => panic!("channel closed after {} events", events.len()),
                Err(_) => panic!(
                    "timed out after {} of {} events: {:?}",
                    events.len(),
                    lines.len(),
                    conversational_order(&events)
                ),
            }
        }
        watcher.stop().await.expect("stop watcher");

        assert_eq!(
            conversational_order(&events),
            vec![
                "user:What is 2+2?".to_string(),
                "assistant:The answer is 4.".to_string()
            ],
            "the watcher must publish the prompt before the answer it caused, whatever order \
             the batches reached the file in"
        );
    }

    /// The same inversion, but the batches arrive in two separate writes: the
    /// child batch is on disk and fully consumed while the parent batch has
    /// not been written at all. The child must be HELD, not forwarded.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_watcher_holds_child_until_late_parent_batch_arrives() {
        let temp_dir = TempDir::new().expect("create temp dir");
        let session_path = temp_dir.path().join("session.jsonl");
        let lines = inverted_batch_transcript();
        let (child_batch, parent_batch) = lines.split_at(3);
        fs::write(&session_path, child_batch.join("\n") + "\n")
            .await
            .expect("write child batch");

        let mut watcher = ClaudeCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("start watcher");

        // Wait for the watcher to consume every byte on disk, then require it
        // to stay silent — far below the 5 s hold limit, so a release here
        // could only be the gate failing to hold.
        let child_bytes = (child_batch.join("\n") + "\n").len() as u64;
        let caught_up = timeout(Duration::from_secs(2), async {
            while watcher.current_offset() < child_bytes {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(caught_up.is_ok(), "watcher never consumed the child batch");

        match timeout(Duration::from_millis(300), rx.recv()).await {
            Err(_) => {}
            Ok(event) => panic!("child batch was published before its parent: {event:?}"),
        }
        assert!(
            !watcher.is_caught_up(),
            "a watcher still holding records is not drained, even at EOF"
        );

        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("open for append");
        file.write_all((parent_batch.join("\n") + "\n").as_bytes())
            .await
            .expect("append parent batch");
        file.flush().await.expect("flush");

        let mut events = Vec::new();
        while events.len() < lines.len() {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(event)) => events.push(event),
                Ok(None) => panic!("channel closed after {} events", events.len()),
                Err(_) => panic!("timed out after {} of {} events", events.len(), lines.len()),
            }
        }
        watcher.stop().await.expect("stop watcher");

        assert_eq!(
            conversational_order(&events),
            vec![
                "user:What is 2+2?".to_string(),
                "assistant:The answer is 4.".to_string()
            ]
        );
    }

    // ========================================================================
    // FSA2 round E (FSA1 class 10): records not converted by design
    // ========================================================================

    /// A synthetic Claude Code 2.1.300-shaped transcript: a prompt and a
    /// reply, then one record of every top-level type, `system` subtype and
    /// `attachment` kind the reader knows and does not convert (and a
    /// `pr-link` that converts, next to one without a URL), then the
    /// `queued_command` attachments it converts, a queued command and a user
    /// record without text, and a last reply; then the records decided after
    /// that (`model_refusal_fallback` in FSA2 round F, and FSA2w's
    /// `agent-setting`, `continued-in`, `model_refusal_no_fallback` and
    /// `thinking_stripped`).
    const RECORDS_NOT_CONVERTED: &str =
        include_str!("../../tests/fixtures/claude-code/records-not-converted.jsonl");

    /// The events of every line of `transcript`, with each line's parsed
    /// record.
    fn parse_lines(transcript: &str) -> Vec<(serde_json::Value, Vec<SessionFileEvent>)> {
        let watcher = ClaudeCodeSessionWatcher::new(PathBuf::from("records.jsonl"));
        transcript
            .lines()
            .enumerate()
            .map(|(index, line)| {
                let (events, _, _) = watcher
                    .parse_record(index as u64, line)
                    .unwrap_or_else(|error| panic!("line {index} was refused: {error}"));
                (
                    serde_json::from_str(line).expect("fixture line is JSON"),
                    events,
                )
            })
            .collect()
    }

    /// An assistant record of `model`, threaded onto `parent`; a sub-agent's
    /// when `sidechain`.
    fn make_assistant_of_model(parent: &str, model: &str, sidechain: bool) -> String {
        let mut record: serde_json::Value =
            serde_json::from_str(&make_tool_use("Read", "call-1", parent)).expect("fixture JSON");
        record["message"]["model"] = serde_json::json!(model);
        record["isSidechain"] = serde_json::json!(sidechain);
        record.to_string()
    }

    /// The model a native Claude Code session reports is its first
    /// main-thread assistant record's `message.model`, reported once and
    /// again only when it changes; a sub-agent's model, the `<synthetic>`
    /// stand-in and a blank model are never reported.
    #[test]
    #[serial_test::parallel(env)]
    fn the_reported_model_is_the_first_assistant_model_and_each_change() {
        let user = make_user_message("hello", None);
        let synthetic = make_assistant_of_model(&entry_uuid(&user), "<synthetic>", false);
        let blank = make_assistant_of_model(&entry_uuid(&synthetic), " ", false);
        let first = make_assistant_of_model(&entry_uuid(&blank), "claude-test-model-a", false);
        let again = make_assistant_of_model(&entry_uuid(&first), "claude-test-model-a", false);
        let sub_agent = make_assistant_of_model(&entry_uuid(&again), "claude-test-model-s", true);
        // A record with no model at all (an older writer's).
        let unnamed = make_assistant_message("text", &entry_uuid(&sub_agent));
        let switched = make_assistant_of_model(&entry_uuid(&unnamed), "claude-test-model-b", false);
        let transcript = [
            user, synthetic, blank, first, again, sub_agent, unnamed, switched,
        ]
        .join("\n");

        let mut reported = ClaudeReportedModel::default();
        let models: Vec<String> = parse_lines(&transcript)
            .into_iter()
            .flat_map(|(_, events)| events)
            .filter_map(|event| reported.observe(&event))
            .collect();
        assert_eq!(models, ["claude-test-model-a", "claude-test-model-b"]);
    }

    /// A `queued_command` attachment is input that reached the model while
    /// a turn ran: a prompt the user typed, or a background task's
    /// notification. It converts to a user message, from a string prompt or
    /// from the text blocks of a block prompt, in thread order; before this
    /// round it was an `Unknown` event and the prompt was lost.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_queued_command_attachments_convert_to_user_messages() {
        let converted: Vec<String> = parse_lines(RECORDS_NOT_CONVERTED)
            .into_iter()
            .flat_map(|(_, events)| events)
            .filter_map(|event| match event.entry_type {
                SessionEntryType::UserMessage { content } => Some(format!("user:{content}")),
                SessionEntryType::AgentMessage { content, .. } => {
                    Some(format!("assistant:{content}"))
                }
                SessionEntryType::Unknown { .. } => None,
                // The PR link (`class10_a_pr_link_converts_to_session_metadata`).
                SessionEntryType::SessionHeader { .. } => Some("pr-link".to_string()),
                other => Some(format!("{other:?}")),
            })
            .collect();
        assert_eq!(
            converted,
            vec![
                "user:Summarise the demo project.",
                "assistant:Reading it now.",
                "pr-link",
                "user:Also list its tests.",
                "user:Background task demo finished.",
                "assistant:Done.",
            ]
        );
    }

    /// Every record the reader does not convert is handed on as `Unknown`
    /// events with its raw line, and names the documented reason
    /// (`docs/research/Claude-Session-File-Format.md`, "Records not
    /// converted by design"); a record that converts names none. A record
    /// type, `system` subtype or attachment kind the reader does not know
    /// names none either, so the audit keeps counting it as `unknown`.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_every_record_not_converted_names_its_reason() {
        let mut by_reason: std::collections::BTreeMap<&str, usize> = Default::default();
        for (record, events) in parse_lines(RECORDS_NOT_CONVERTED) {
            let reason = ClaudeCodeSessionWatcher::ignored_reason(&record);
            let converts = events
                .iter()
                .any(|event| !matches!(event.entry_type, SessionEntryType::Unknown { .. }));
            if converts {
                assert_eq!(reason, None, "a converted record names no reason: {record}");
                continue;
            }
            assert!(
                events.iter().all(|event| event.raw_json.is_some()),
                "an ignored record keeps its raw line"
            );
            let reason = reason.unwrap_or_else(|| panic!("no reason for {record}"));
            *by_reason.entry(reason.as_str()).or_default() += 1;
        }
        let expected: std::collections::BTreeMap<&str, usize> = [
            ("api-request-log", 3),
            ("empty-content", 2),
            ("file-history", 2),
            ("injected-context", 12),
            ("instructions", 10),
            ("queue-log", 1),
            // FSA2w added `thinking_stripped` (runtime-state), `agent-setting`
            // and `continued-in` (session-metadata) and
            // `model_refusal_no_fallback` (ui-notice).
            ("runtime-state", 15),
            ("session-metadata", 14),
            ("ui-notice", 12),
        ]
        .into_iter()
        .collect();
        assert_eq!(by_reason, expected);

        for unknown in [
            serde_json::json!({"type": "future-record", "sessionId": "s"}),
            serde_json::json!({"type": "system", "subtype": "future_subtype", "uuid": "u"}),
            serde_json::json!({"type": "attachment", "attachment": {"type": "future_kind"}}),
            serde_json::json!({"type": "attachment"}),
            serde_json::json!({"type": "user", "message": {"role": "user",
                "content": [{"type": "document", "source": {}}]}}),
        ] {
            assert_eq!(
                ClaudeCodeSessionWatcher::ignored_reason(&unknown),
                None,
                "not decided, so unknown: {unknown}"
            );
        }
    }

    /// FSA2 round E review: a `pr-link` record is often the only place a
    /// transcript names the PR the session is linked to. It converts to a
    /// `SessionHeader` that carries the PR as metadata, with an empty
    /// session ID and cwd so it never stands for the session's identity,
    /// and keeps its raw line; one without a URL stays `Unknown` as session
    /// metadata. Before the review it was `Unknown`, and the PR URL reached
    /// neither the AHR nor the index.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_a_pr_link_converts_to_session_metadata() {
        let lines = parse_lines(RECORDS_NOT_CONVERTED);
        let pr_links: Vec<_> =
            lines.iter().filter(|(record, _)| record["type"] == "pr-link").collect();
        assert_eq!(pr_links.len(), 2, "the fixture holds two PR links");

        let (record, events) = pr_links[0];
        assert_eq!(ClaudeCodeSessionWatcher::ignored_reason(record), None);
        assert_eq!(events.len(), 1, "{events:?}");
        match &events[0].entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert!(session_id.is_empty() && cwd.is_empty(), "{events:?}");
                assert_eq!(
                    metadata,
                    &serde_json::json!({
                        (ah_core::SESSION_INFO_PR_URL): "https://example.invalid/demo/pull/7",
                        (ah_core::SESSION_INFO_PR_NUMBER): 7,
                        (ah_core::SESSION_INFO_PR_REPOSITORY): "demo/demo",
                    })
                );
            }
            other => panic!("expected a SessionHeader, got {other:?}"),
        }
        assert!(events[0].raw_json.is_some(), "it keeps its raw line");
        let observed = events[0].entry_type.to_observed_event_kind().expect("an event");
        assert_eq!(
            observed.linked_pull_request_url(),
            Some("https://example.invalid/demo/pull/7")
        );
        assert!(!observed.names_session());

        let (record, events) = pr_links[1];
        assert!(
            matches!(
                events.as_slice(),
                [event] if matches!(event.entry_type, SessionEntryType::Unknown { .. })
            ),
            "{events:?}"
        );
        assert_eq!(
            ClaudeCodeSessionWatcher::ignored_reason(record),
            Some(IgnoredRecordReason::SessionMetadata)
        );
    }

    // ========================================================================
    // FSA2m residuals: artifact, plan-mode and diagnostics records
    // ========================================================================

    /// A synthetic Claude Code 2.1.220/2.1.280-shaped transcript: a prompt,
    /// the plan-mode reminders around an `ExitPlanMode` call, the plan file
    /// reference Claude Code re-injects after a compaction, IDE diagnostics,
    /// the artifact-panel records (`frame-link` with and without a frame URL,
    /// `artifact-autoreact-ledger`, `artifact-comment-monitor`) and a reply.
    const ARTIFACT_PLAN_AND_DIAGNOSTICS: &str = include_str!(
        "../../tests/fixtures/claude-code/fsa2m-artifact-plan-and-diagnostics-records.jsonl"
    );

    /// The m4 audit of 2026-10-23 counted these records as `unknown` without
    /// a reason: no list of the reader named them. Each is now decided
    /// (`docs/research/Claude-Session-File-Format.md`, "Records not
    /// converted by design"): it is still handed on as one `Unknown` event
    /// that keeps its raw line, and names its reason. The prompt, the
    /// `ExitPlanMode` call (which holds the plan) and the reply convert as
    /// before. Before the fix every one of these records named no reason.
    #[test]
    #[serial_test::parallel(env)]
    fn fsa2m_artifact_plan_and_diagnostics_records_name_their_reason() {
        let mut decided: Vec<(String, &str)> = Vec::new();
        let mut converted = Vec::new();
        for (record, events) in parse_lines(ARTIFACT_PLAN_AND_DIAGNOSTICS) {
            let label = match record.pointer("/attachment/type").and_then(|kind| kind.as_str()) {
                Some(kind) => format!("attachment/{kind}"),
                None => record["type"].as_str().unwrap_or_default().to_string(),
            };
            let unknown_only = !events.is_empty()
                && events
                    .iter()
                    .all(|event| matches!(event.entry_type, SessionEntryType::Unknown { .. }));
            if !unknown_only {
                assert_eq!(
                    ClaudeCodeSessionWatcher::ignored_reason(&record),
                    None,
                    "a converted record names no reason: {label}"
                );
                converted.push(label);
                continue;
            }
            assert!(
                events.iter().all(|event| event.raw_json.is_some()),
                "an ignored record keeps its raw line: {label}"
            );
            let reason = ClaudeCodeSessionWatcher::ignored_reason(&record)
                .map_or("<none>", IgnoredRecordReason::as_str);
            decided.push((label, reason));
        }
        assert_eq!(converted, vec!["user", "assistant", "assistant"]);
        let decided: Vec<(&str, &str)> =
            decided.iter().map(|(label, reason)| (label.as_str(), *reason)).collect();
        assert_eq!(
            decided,
            vec![
                ("attachment/plan_mode", "runtime-state"),
                ("attachment/plan_mode_exit", "runtime-state"),
                ("attachment/plan_file_reference", "injected-context"),
                ("attachment/diagnostics", "injected-context"),
                ("frame-link", "session-metadata"),
                ("frame-link", "session-metadata"),
                ("artifact-autoreact-ledger", "session-metadata"),
                ("artifact-comment-monitor", "session-metadata"),
            ]
        );
        // A transcript of only these records is a Claude Code transcript
        // with nothing to convert, not a file of another format.
        for record_type in [
            "frame-link",
            "artifact-autoreact-ledger",
            "artifact-comment-monitor",
        ] {
            assert!(is_claude_record_type(record_type), "{record_type}");
        }
        // An attachment kind that appears in a later release is still
        // handed on with its raw line, and stays undecided (`unknown`).
        let future = r#"{"type":"attachment","attachment":{"type":"a_later_kind"},"uuid":"u-later","parentUuid":null}"#;
        let (events, _, _) = ClaudeCodeSessionWatcher::new(PathBuf::from("later.jsonl"))
            .parse_record(0, future)
            .expect("a later attachment kind parses");
        assert!(
            matches!(
                events.as_slice(),
                [event] if matches!(event.entry_type, SessionEntryType::Unknown { .. })
                    && event.raw_json.as_deref() == Some(future)
            ),
            "{events:?}"
        );
        assert_eq!(
            ClaudeCodeSessionWatcher::ignored_reason(&serde_json::from_str(future).expect("JSON")),
            None
        );
    }

    const M1_MINI_SESSION_STATE: &str =
        include_str!("../../tests/fixtures/claude-code/fsa2m-m1-mini-session-state-records.jsonl");

    /// FSA2m, the m1-mini audit of 2026-11-16 (Claude Code 1.0.0 as
    /// recorded, 2.1.272–2.1.312): four records named no reason and were
    /// counted `unknown`. Each is now decided: the session's own title
    /// (`custom-title`) and the tools it used (`tools-used`) are session
    /// state, the scheduled tasks it carries over (`session_cron_carry`) are
    /// runtime state, and the note beside a Bash result
    /// (`bash_output_audience_note`) is context for the model. The prompt,
    /// the call, its result and the reply convert as before. Synthetic
    /// fixture; before the fix all four reasons were `<none>`.
    #[test]
    #[serial_test::parallel(env)]
    fn fsa2m_m1_mini_session_state_records_name_their_reason() {
        let mut decided: Vec<(String, &str)> = Vec::new();
        let mut converted = Vec::new();
        for (record, events) in parse_lines(M1_MINI_SESSION_STATE) {
            let label = match record.pointer("/attachment/type").and_then(|kind| kind.as_str()) {
                Some(kind) => format!("attachment/{kind}"),
                None => record["type"].as_str().unwrap_or_default().to_string(),
            };
            let unknown_only = !events.is_empty()
                && events
                    .iter()
                    .all(|event| matches!(event.entry_type, SessionEntryType::Unknown { .. }));
            if !unknown_only {
                assert_eq!(
                    ClaudeCodeSessionWatcher::ignored_reason(&record),
                    None,
                    "a converted record names no reason: {label}"
                );
                converted.push(label);
                continue;
            }
            assert!(
                events.iter().all(|event| event.raw_json.is_some()),
                "an ignored record keeps its raw line: {label}"
            );
            let reason = ClaudeCodeSessionWatcher::ignored_reason(&record)
                .map_or("<none>", IgnoredRecordReason::as_str);
            decided.push((label, reason));
        }
        assert_eq!(converted, vec!["user", "assistant", "user", "assistant"]);
        let decided: Vec<(&str, &str)> =
            decided.iter().map(|(label, reason)| (label.as_str(), *reason)).collect();
        assert_eq!(
            decided,
            vec![
                ("attachment/bash_output_audience_note", "injected-context"),
                ("attachment/session_cron_carry", "runtime-state"),
                ("custom-title", "session-metadata"),
                ("tools-used", "session-metadata"),
            ]
        );
        // A transcript of only these session-state records is a Claude Code
        // transcript with nothing to convert, not a file of another format.
        for record_type in ["custom-title", "tools-used"] {
            assert!(is_claude_record_type(record_type), "{record_type}");
        }
    }

    /// FSA8 (m4's audit, 2026-12-05): Claude Code 2.1.300 and later write a
    /// `session-owner` record, the account and organization a session
    /// belongs to (`accountUuid`, `organizationUuid`, `sessionId`; ids only,
    /// "last wins" state). It is session metadata: still handed on with its
    /// raw line, never converted, and a transcript of only such records is
    /// a Claude Code transcript with nothing to convert, not another
    /// format's file. Before, the type was unknown, so a metadata-only
    /// transcript that held one was refused as unconvertible.
    #[test]
    fn session_owner_records_are_session_metadata() {
        assert!(is_claude_record_type("session-owner"));
        let line = r#"{"type":"session-owner","accountUuid":"acct-1","organizationUuid":"org-1","sessionId":"s-1"}"#;
        let record: serde_json::Value = serde_json::from_str(line).expect("json");
        assert_eq!(
            ClaudeCodeSessionWatcher::ignored_reason(&record).map(IgnoredRecordReason::as_str),
            Some("session-metadata")
        );
        let (events, _, _) = ClaudeCodeSessionWatcher::new(PathBuf::from("owner.jsonl"))
            .parse_record(0, line)
            .expect("a session-owner record parses");
        assert!(
            events.iter().all(
                |event| matches!(event.entry_type, SessionEntryType::Unknown { .. })
                    && event.raw_json.is_some()
            ),
            "handed on with its raw line, not converted: {events:?}"
        );
    }
}

#[cfg(test)]
mod parent_chain_gate_tests {
    use super::super::{CAUSAL_HOLD_LIMIT, ParentChainGate, SessionEntryType, SessionFileEvent};
    use ah_core::observed_events::AgentType;
    use chrono::{DateTime, TimeZone, Utc};
    use std::time::{Duration, Instant};

    fn event(offset: u64, label: &str, at_ms: i64) -> SessionFileEvent {
        let mut event = SessionFileEvent::new(
            format!("event-{label}"),
            SessionEntryType::UserMessage {
                content: label.to_string(),
            },
            offset,
            AgentType::ClaudeCode,
        );
        event.detected_at = stamp(at_ms);
        event
    }

    fn stamp(at_ms: i64) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(at_ms).single().expect("valid millisecond stamp")
    }

    fn labels(events: &[SessionFileEvent]) -> Vec<String> {
        events
            .iter()
            .map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => content.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    /// A grandchild held behind a child held behind a parent is released in
    /// one cascade, in causal order.
    #[test]
    #[serial_test::parallel(env)]
    fn releases_a_multi_level_chain_when_the_root_arrives() {
        let mut gate = ParentChainGate::new();
        let now = Instant::now();

        assert!(
            gate.admit(
                event(200, "grandchild", 300),
                Some("c".into()),
                Some("b".into()),
                now
            )
            .is_empty()
        );
        assert!(
            gate.admit(
                event(100, "child", 200),
                Some("b".into()),
                Some("a".into()),
                now
            )
            .is_empty()
        );
        assert_eq!(gate.held_count(), 2);

        let released = gate.admit(event(0, "root", 100), Some("a".into()), None, now);
        assert_eq!(labels(&released), vec!["root", "child", "grandchild"]);
        assert_eq!(gate.held_count(), 0);
    }

    /// A record whose parent lives in another file (a resumed or forked
    /// session) must not be held forever: the bound releases it in file order.
    #[test]
    #[serial_test::parallel(env)]
    fn releases_an_orphan_at_the_hold_limit() {
        let mut gate = ParentChainGate::new();
        let now = Instant::now();

        assert!(
            gate.admit(
                event(0, "orphan", 100),
                Some("child".into()),
                Some("parent-in-another-file".into()),
                now
            )
            .is_empty()
        );
        assert!(
            gate.release_expired(now + CAUSAL_HOLD_LIMIT - Duration::from_millis(1))
                .is_empty()
        );

        let released = gate.release_expired(now + CAUSAL_HOLD_LIMIT);
        assert_eq!(labels(&released), vec!["orphan"]);
        assert_eq!(gate.held_count(), 0);

        // Releasing the orphan marks it seen, so its own children flow.
        let follow_up = gate.admit(
            event(10, "follow-up", 200),
            Some("g".into()),
            Some("child".into()),
            now,
        );
        assert_eq!(labels(&follow_up), vec!["follow-up"]);
    }

    /// Records with no identity of their own (Claude's `mode`, `ai-title`,
    /// `file-history-snapshot` rows) pass straight through: nothing can be
    /// waiting on them, so holding them would only add latency.
    #[test]
    #[serial_test::parallel(env)]
    fn passes_through_records_without_a_uuid() {
        let mut gate = ParentChainGate::new();
        let now = Instant::now();
        let released = gate.admit(event(0, "no-uuid", 100), None, Some("unseen".into()), now);
        assert_eq!(labels(&released), vec!["no-uuid"]);
        assert_eq!(gate.held_count(), 0);
    }

    /// A reordered release must not move a downstream timestamp backwards:
    /// the AHR payload and the REST projection both read `detected_at`.
    #[test]
    #[serial_test::parallel(env)]
    fn re_stamps_released_events_so_time_never_runs_backwards() {
        let mut gate = ParentChainGate::new();
        let now = Instant::now();

        // The child was DETECTED first (it reached the file first) but is
        // caused by a parent detected later.
        assert!(
            gate.admit(
                event(0, "child", 5_000),
                Some("b".into()),
                Some("a".into()),
                now
            )
            .is_empty()
        );
        let released = gate.admit(event(100, "parent", 9_000), Some("a".into()), None, now);

        assert_eq!(labels(&released), vec!["parent", "child"]);
        assert_eq!(released[0].detected_at, stamp(9_000));
        assert_eq!(
            released[1].detected_at,
            stamp(9_000),
            "the child's earlier detection stamp must be lifted to the parent's"
        );
    }

    /// `mark_seen` is what lets a `start_from_end` watcher forward the tail
    /// immediately instead of holding every record for the full limit.
    #[test]
    #[serial_test::parallel(env)]
    fn seeded_parents_release_immediately() {
        let mut gate = ParentChainGate::new();
        gate.mark_seen("skipped-prefix-uuid");
        let released = gate.admit(
            event(0, "tail", 100),
            Some("tail-uuid".into()),
            Some("skipped-prefix-uuid".into()),
            Instant::now(),
        );
        assert_eq!(labels(&released), vec!["tail"]);
    }

    /// FSA2 round C2: a held record with several events (a Claude Code
    /// record with several content blocks) is released whole, its events in
    /// their order, before the record that hangs from it, whether the parent
    /// arrives, the hold expires or the gate drains. A record with no events
    /// still threads the chain.
    #[test]
    #[serial_test::parallel(env)]
    fn holds_and_releases_every_event_of_a_record_together() {
        let now = Instant::now();
        let held = |gate: &mut ParentChainGate| {
            assert!(
                gate.admit_record(
                    100,
                    vec![event(100, "block-0", 200), event(100, "block-1", 200)],
                    Some("b".into()),
                    Some("a".into()),
                    now,
                )
                .is_empty()
            );
            assert!(
                gate.admit_record(150, Vec::new(), Some("c".into()), Some("b".into()), now)
                    .is_empty()
            );
            assert!(
                gate.admit(
                    event(200, "child", 300),
                    Some("d".into()),
                    Some("c".into()),
                    now
                )
                .is_empty()
            );
            assert_eq!(gate.held_count(), 3);
        };
        let order = ["block-0", "block-1", "child"];

        let mut gate = ParentChainGate::new();
        held(&mut gate);
        let released = gate.admit(event(0, "root", 100), Some("a".into()), None, now);
        assert_eq!(labels(&released), ["root", order[0], order[1], order[2]]);

        let mut gate = ParentChainGate::new();
        held(&mut gate);
        assert_eq!(
            labels(&gate.release_expired(now + CAUSAL_HOLD_LIMIT)),
            order
        );

        let mut gate = ParentChainGate::new();
        held(&mut gate);
        assert_eq!(labels(&gate.drain()), order);
        assert_eq!(gate.held_count(), 0);
    }

    /// Shutdown must not swallow a held record.
    #[test]
    #[serial_test::parallel(env)]
    fn drain_releases_everything_still_held() {
        let mut gate = ParentChainGate::new();
        let now = Instant::now();
        assert!(
            gate.admit(
                event(100, "second", 200),
                Some("c".into()),
                Some("b".into()),
                now
            )
            .is_empty()
        );
        assert!(
            gate.admit(
                event(0, "first", 100),
                Some("b".into()),
                Some("a".into()),
                now
            )
            .is_empty()
        );
        assert_eq!(gate.held_count(), 2);

        let released = gate.drain();
        assert_eq!(labels(&released), vec!["first", "second"]);
        assert_eq!(gate.held_count(), 0);
    }
}
