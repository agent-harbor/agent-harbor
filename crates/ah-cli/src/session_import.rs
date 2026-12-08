// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Faithful conversion of a native agent session into an imported AHR
//! recording (`specs/Fleet-Session-Archive.md` §3 and Goal 3).
//!
//! `ah session import` converts a session file that Agent Harbor never
//! recorded into the AHR the central server stores for recorded sessions. The
//! conversion is the import pipeline the later stages share: the dry-run audit
//! runs it without writing, `--upload` sends its frames to the standard
//! recording routes, and resume reads the result back. This module is
//! therefore split into a pure conversion ([`convert_native_session`],
//! which returns [`ConvertedSession`]) and a writer
//! ([`write_frames_to_ahr`]).
//!
//! # What a converted session holds
//!
//! Every frame is one `AgentEvent` record whose payload is
//! [`SessionEvent`] JSON, the type every server reader of `events.ahr`
//! decodes (§3 "Upload format"). Frames are numbered from 1, because the
//! server drops every frame at or below the session's `acknowledged_seq`,
//! which starts at 0.
//!
//! - **Session information** (cwd, git branch, agent, agent version, model,
//!   native session ID, parent session, origin host, native path and
//!   [`CONVERTER_VERSION`]) is a [`SessionEvent::Log`] record at `info` level
//!   whose payload also carries an [`IMPORT_EXTENSION_FIELD`] object with
//!   `"record": "session_info"`. Frame 1 is always one; another follows
//!   whenever a later native record reveals or changes a field, so a branch
//!   switch part-way is kept.
//! - **The account handoff** is frame 2, a [`SessionEvent::SessionAccountHandoff`]
//!   (`specs/Fleet-Session-Archive.md` §3 "The frames of an imported
//!   session"; `specs/Persistent-Agents.md` § Seeding a session): that of a
//!   session with no account (no associated account, no allow-list, an empty
//!   exposure set) with the import's workspace facts, the repository the
//!   native file names for the session's working directory (none when it names
//!   none) and a view that is the whole workspace. It is written with the
//!   first record, from what that record states, so it is derived from the
//!   native file alone and the conversion stays prefix-stable. A seed from the
//!   imported session takes it, as it takes any recording's handoff.
//! - **Conversation records** map to `UserInput`, `Thought` (with reasoning
//!   `session-file:thinking` for thinking text, as the live recorder writes
//!   it), `ToolUse` and `ToolResult`. A tool result is its own frame, carrying
//!   the call's ID, so the index reads the output and the conversion never
//!   rewrites an earlier frame.
//! - **Native records without a mapping** are kept verbatim: a
//!   [`SessionEvent::Log`] record at `debug` level whose message is the native
//!   line and whose extension object has `"record": "native"`, the native
//!   record type and a [`RawRecordReason`]. The server's readers decode it as
//!   an ordinary log event, so nothing skips it with a warning, and its text
//!   (a URL, say) reaches the index.
//!
//! The extension object is an extra key of the `SessionEvent` JSON object,
//! the same technique the server's delivery bookkeeping uses: `SessionEvent`
//! ignores keys it does not know, so a reader that wants only the event
//! decodes it unchanged, and one that knows the import (the AHR-to-timeline
//! reader of `ah session export`) reads the key from the raw payload.
//!
//! Every record keeps its native timestamp: the AHR record's `ts_ns` and the
//! event's `timestamp` (Unix milliseconds) are the record's own. A record that
//! has none takes the timestamp of the latest record before it that has one,
//! and 0 (unknown) when no earlier record has one.
//!
//! # Every record, and prefix stability
//!
//! A session is converted record by record, and every record yields its
//! frames or a raw record, so no native record is dropped:
//!
//! - A session that is one JSONL file (Claude Code, Codex, Gemini, Qwen,
//!   Copilot, Grok, an AntiGravity transcript, Goose's JSONL) is converted
//!   line by line ([`ConversionMode::Lines`]). The frames of a line depend
//!   only on that line and the lines before it, and the conversion covers the
//!   file up to and including its last newline (the _covered bytes_ of §3
//!   "Native-file check"; a record still being written is not covered). So
//!   converting a prefix of a file yields a prefix of the frames the whole
//!   file yields, with the same sequence numbers, and an upload of a grown
//!   file sends only the frames past the server's `acknowledged_seq`.
//! - A session held in a store (a Goose `sessions.db` or OpenCode
//!   `opencode.db` session, an OpenCode 1.1 `storage/` tree, an AntiGravity
//!   trajectory store) is converted from its records, read whole and in
//!   order ([`ConversionMode::StoreRecords`],
//!   `ah_agents::session_watchers::store_records`). OpenCode and AntiGravity
//!   update records in place, so this is not prefix-stable, and a session
//!   whose store changed is re-imported in full.
//!
//! - A session of a read-only source (Cursor, VS Code Copilot Chat,
//!   Windsurf, Zed), or a pre-0.4x Gemini CLI session (one JSON document), is converted from the events its reader hands on
//!   ([`ConversionMode::Watcher`]); the reader hands on every record it does
//!   not convert as an `Unknown` event with its raw record, which is carried
//!   raw. Not prefix-stable.
//!
//! [`ConvertedSession::prefix_stable`] says which applies. The agents' own
//! parsers map the records (the ones the live watchers use, so the import and
//! a live recording agree); this module reads the session fields, the
//! timestamps and the records nothing maps.
//!
//! # Sub-agents
//!
//! A sub-agent transcript is a session of its own, linked to its parent by
//! [`ImportProvenance::parent_native_session_id`]; registration (FSA4)
//! resolves that ID, under the same origin and agent, to the parent's server
//! session for `parent_session_ids`:
//!
//! - Claude Code writes a sub-agent's transcript to
//!   `<slug>/<session-id>/subagents/agent-<id>.jsonl`. Its records carry the
//!   parent's `sessionId`, so the sub-agent's own ID is the file stem (the
//!   per-agent path rule, as federated search reports it).
//! - Codex writes every thread to its own rollout. A spawned sub-agent's
//!   `session_meta` names its parent in `parent_thread_id` (or in
//!   `source.subagent.thread_spawn.parent_thread_id`), and a fork names the
//!   thread it was forked from in `forked_from_id`
//!   (`codex-rs/protocol/src/protocol.rs`, `SessionMeta`).
//! - AntiGravity writes no sub-agent transcript: its transcript flattens a
//!   sub-agent into `INVOKE_SUBAGENT` entries of the parent, which are kept
//!   there (`docs/research/AntiGravity-Session-File-Format.md`).
//! - OpenCode keeps a sub-agent's session as a session of its own, whose
//!   session row (or file) names the spawning session in `parent_id`
//!   (`parentID` in the storage tree).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ah_agents::agy_session::source as agy_source;
use ah_agents::agy_session::trajectory::{self as agy_trajectory, AgyStoreKind};
use ah_agents::session_identity::{self, SourceIdentity};
use ah_agents::session_watchers::claude_code::is_claude_record_type;
use ah_agents::session_watchers::codex::{CodexSessionEventParser, CodexSessionWatcher};
use ah_agents::session_watchers::gemini::{GeminiNoEventReason, GeminiRecord, GeminiRecordReader};
use ah_agents::session_watchers::store_records;
use ah_agents::session_watchers::{
    AntiGravitySessionWatcher, CopilotSessionWatcher, GooseSessionWatcher, GrokSessionWatcher,
    OpenCodeSessionWatcher, QwenSessionWatcher, SessionEntryType, SessionFileEvent,
    holds_recognized_records,
};
use ah_core::{SESSION_INFO_PR_NUMBER, SESSION_INFO_PR_REPOSITORY, SESSION_INFO_PR_URL};
use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
use ah_recorder::{AhrWriter, WriterConfig};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionToolStatus};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::session_file_cmd::{
    NativeReadOptions, NativeSessionRead, SessionFileAgent, create_watcher, read_native_session,
    reads_jsonl, scan_jsonl_input, warn_skipped_lines,
};

/// The version of the conversion this module performs.
///
/// Raise it whenever the frames a native session converts to change, for the
/// same input: a new mapping, a changed payload, a record that used to be
/// carried raw and is now mapped. The reason stored with a record carried raw
/// ([`RawRecordReason`]) is diagnostic and does not count: a record type the
/// converter learns but still carries raw keeps the version, and nothing is
/// re-uploaded (approved 2026-12-06). The server stores the version each imported
/// session was converted with and re-imports a session when a higher version
/// registers it, so the archive picks up converter fixes; it refuses a lower
/// one (`specs/Fleet-Session-Archive.md` §3 "`converter_version`"). The AHR
/// format version (`AHR_VERSION`) is unrelated: it changes only with the file
/// format.
///
/// Version 2 adds frame 2, the session's account handoff (FM2 Spec Changes
/// record 24).
pub const CONVERTER_VERSION: u32 = 2;

/// The key of the import's extension object in a `SessionEvent` payload.
pub const IMPORT_EXTENSION_FIELD: &str = "ah_import";

/// `record` of the extension object of a session-information frame.
pub const SESSION_INFO_RECORD: &str = "session_info";

/// `record` of the extension object of a native record carried raw.
pub const NATIVE_RECORD: &str = "native";

/// The largest frame payload a conversion writes: 32 MiB
/// (`specs/Fleet-Session-Archive.md` §3 "Upload format").
///
/// One native record makes one frame of about its own size, and the AHR
/// format bounds a frame only by its `u32` length, so without a bound a
/// single huge record (a tool output of hundreds of MiB) could not be
/// uploaded at all: the recording append route accepts at most
/// [`ah_rest_api_contract::RECORDING_APPEND_MAX_BODY_BYTES`] (64 MiB), twice
/// this bound. A payload over it is cut down by [`bound_frame_payload`], and
/// says so in its extension object ([`TRUNCATED_FIELD`]).
pub const MAX_FRAME_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;

/// The key, in the extension object, that marks a payload cut down to
/// [`MAX_FRAME_PAYLOAD_BYTES`]: `{"original_bytes", "original_sha256",
/// "fields"}` (the payload's length and SHA-256 before the cut, and the JSON
/// pointers of the string values that were shortened).
pub const TRUNCATED_FIELD: &str = "truncated";

/// The text that ends a string value [`bound_frame_payload`] shortened.
const TRUNCATION_NOTE: &str = "\n[ah session import: the rest of this value was cut: the record exceeded the 32 MiB frame bound]";

/// The reasoning marker of a `Thought` that is thinking text, as the live
/// recorder writes it (`fusion_feed_from_session_file_event` in
/// `crates/ah-tui/src/record.rs`).
pub const THINKING_REASONING: &str = "session-file:thinking";

/// The `user_name` of an imported user turn, as the live recorder writes it.
const NATIVE_SESSION_USER: &str = "native-session";

/// The tool name of a result whose call is not in the covered bytes.
const UNKNOWN_TOOL_NAME: &str = "unknown";

/// How [`convert_native_session`] converts one input.
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// The native format; detected from the path when `None`.
    pub source_agent: Option<SessionFileAgent>,
    /// The host the session is imported from; this machine's host name when
    /// `None`.
    pub origin_host: Option<String>,
}

/// How a session relates to the session named as its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentRelation {
    /// A sub-agent the parent spawned (Claude Code `subagents/`, a Codex
    /// `thread_spawn`).
    SubAgent,
    /// A fork of the parent (Codex `forked_from_id`).
    Fork,
}

/// What a converted session says about where it came from (Goal 3).
///
/// Each field is the first value the session records, which for the working
/// directory is the one it started in (Native-Session-Migration.md R4); the
/// frames keep every later change. Registration (FSA4) sends these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportProvenance {
    pub agent: SessionFileAgent,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    /// The working directory as recorded (it may be another platform's path).
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    /// The session's own ID: its native metadata, else the per-agent path rule
    /// (Native-Session-Migration.md R3).
    pub native_session_id: String,
    pub native_path: PathBuf,
    /// The native ID of the session this one is a sub-agent or fork of.
    pub parent_native_session_id: Option<String>,
    pub parent_relation: Option<ParentRelation>,
    pub origin_host: String,
    pub converter_version: u32,
    /// The earliest and latest native record timestamps.
    pub first_record_at: Option<DateTime<Utc>>,
    pub last_record_at: Option<DateTime<Utc>>,
}

/// How a session was converted; see the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversionMode {
    /// Line by line over the covered bytes: lossless and prefix-stable.
    Lines,
    /// From the records of a store session, read whole: lossless, not
    /// prefix-stable.
    StoreRecords,
    /// From the events the agent's session reader hands on, for the
    /// read-only sources whose records the import does not read itself
    /// (Cursor, VS Code Copilot Chat, Windsurf, Zed) and for a pre-0.4x Gemini
    /// CLI session (one JSON document); not prefix-stable.
    /// Their readers hand on every record they do not convert as an
    /// `Unknown` event with its raw record
    /// (`specs/Native-Session-Migration.md` R2, "Records not converted by
    /// design"), which is carried raw here.
    Watcher,
}

/// Why a native record is carried raw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RawRecordReason {
    /// The line is not JSON.
    NotJson,
    /// The converter does not know the record (an unknown record type, or a
    /// shape the parser rejects).
    NotUnderstood,
    /// The record is known but maps to no `SessionEvent` (metadata and
    /// bookkeeping records).
    NoSessionEvent,
    /// Parts of the record were mapped and parts have no mapping (a content
    /// block of an unknown type, say); the record is kept whole as well.
    PartiallyMapped,
}

/// One frame of a converted session: an `AgentEvent` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFrame {
    /// The frame sequence number, from 1; the record's `event_idx`.
    pub seq: u32,
    /// The native timestamp, in nanoseconds since the Unix epoch.
    pub timestamp_ns: u64,
    /// [`session_event_kind_tag`] of the payload's event.
    pub kind_tag: u8,
    /// `SessionEvent` JSON, with the extension object where there is one.
    pub payload: Vec<u8>,
}

impl ImportFrame {
    /// The AHR record this frame is.
    pub fn to_record(&self) -> Record {
        Record::AgentEvent(RecAgentEvent::new(
            self.timestamp_ns,
            self.seq,
            self.kind_tag,
            self.payload.clone(),
        ))
    }
}

/// Counts of one conversion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImportStats {
    /// Non-empty native records converted (lines, in [`ConversionMode::Lines`]).
    pub native_records: u64,
    /// Frames that are mapped conversation events.
    pub mapped_events: u64,
    /// Frames that carry a native record raw.
    pub raw_records: u64,
    /// Session-information frames.
    pub session_info_records: u64,
    /// Account-handoff frames: 1 (frame 2) for a conversion that wrote any
    /// frame.
    pub account_handoff_records: u64,
    /// Lines that are not JSON (carried raw).
    pub unparseable_records: u64,
    /// Bytes converted: up to and including the last newline
    /// ([`ConversionMode::Lines`]), or the records as JSON Lines
    /// ([`ConversionMode::StoreRecords`]).
    pub covered_bytes: u64,
    /// Bytes after the last newline: a record still being written, left for
    /// the next import.
    pub uncovered_tail_bytes: u64,
}

/// A native session converted to import frames, not yet written anywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertedSession {
    pub provenance: ImportProvenance,
    pub mode: ConversionMode,
    /// Converting a prefix of the covered bytes yields a prefix of `frames`.
    pub prefix_stable: bool,
    pub frames: Vec<ImportFrame>,
    pub stats: ImportStats,
    /// Problems that did not stop the conversion (an unreadable AntiGravity
    /// database, say).
    pub warnings: Vec<String>,
    /// The bytes the session was converted from, whose length and SHA-256
    /// the registration carries (`specs/Fleet-Session-Archive.md` §3
    /// "Native-file check").
    pub covered: CoveredBytes,
    /// Every native record is one the agent's format is known to write
    /// (`specs/Native-Session-Migration.md` R2): set only for a format whose
    /// record vocabulary is pinned (Claude Code, Codex, Gemini CLI, Grok,
    /// Muse), and for a
    /// store session whose store holds no record of it. A conversion with no
    /// conversation event and this set is an [`EmptySession`], not a refusal
    /// of the wrong file.
    pub recognized_records_only: bool,
    /// The native records the converter did not understand (carried raw as
    /// not understood, or not JSON), apart from those carried raw by design.
    pub unrecognized_records: u64,
}

/// The refusal of a session with nothing to import: its records are all the
/// agent's own non-conversational ones (the injected context of a Codex
/// session that never got a prompt, a Claude Code transcript of state
/// records, a Muse session opened and closed without a turn), or its store
/// holds no record of it (an AntiGravity trajectory with no step). R2 of
/// `specs/Native-Session-Migration.md` calls it an empty session: no failure,
/// and nothing to convert. `ah session import --upload` reports it
/// `excluded` with the reason `empty` (`specs/Fleet-Session-Archive.md` §3
/// "Exclusions"); the audit counts it `empty`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptySession {
    pub agent: SessionFileAgent,
    pub path: PathBuf,
    /// The native records read, none of them conversation.
    pub native_records: u64,
}

impl std::fmt::Display for EmptySession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "parsed no conversation events from {}: an empty {} session ({} native records, all \
             the agent's own records of a session without conversation); there is nothing to \
             import",
            self.path.display(),
            self.agent.as_str(),
            self.native_records
        )
    }
}

impl std::error::Error for EmptySession {}

/// The refusal of a conversion that found no conversation event although
/// not every record is one the agent writes without conversation (R2 of
/// `specs/Native-Session-Migration.md`): some record is not understood, so
/// the file may not be a session of this agent, or its format drifted.
/// Unlike [`EmptySession`] this is a failure. Its message names the path;
/// `ah session-file audit` reports only its structural class
/// ([`NoConversationEvents::class`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoConversationEvents {
    pub agent: SessionFileAgent,
    pub path: PathBuf,
    /// The native records read.
    pub native_records: u64,
    /// How many of them the converter did not understand (carried raw as
    /// not understood, or not JSON).
    pub unrecognized_records: u64,
}

impl NoConversationEvents {
    /// The structural class of the refusal, which never quotes a record or
    /// a path: `no-conversation-events`, with `:unrecognized-records` when
    /// some record was not understood (the usual cause: a record type the
    /// reader does not know, which the audit lists as `unknown`) and
    /// `:all-known-records` when every record was understood but none
    /// converted and the agent's record vocabulary is not pinned.
    pub fn class(&self) -> &'static str {
        if self.unrecognized_records > 0 {
            "no-conversation-events:unrecognized-records"
        } else {
            "no-conversation-events:all-known-records"
        }
    }
}

impl std::fmt::Display for NoConversationEvents {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "parsed no conversation events from {} as a {} session ({} native records, all \
             carried raw); is this the right file and --agent?",
            self.path.display(),
            self.agent.as_str(),
            self.native_records
        )
    }
}

impl std::error::Error for NoConversationEvents {}

/// The _covered bytes_ of a converted session (`specs/Fleet-Session-Archive.md`
/// §3 "Native-file check"): a JSONL session file up to and including its last
/// newline ([`ConversionMode::Lines`]); a store session's records as JSON Lines
/// ([`ConversionMode::StoreRecords`]); and for a session converted from its
/// reader's events ([`ConversionMode::Watcher`]), which has no record bytes the
/// conversion reads in order, its frames' payloads as JSON Lines. The last two
/// are not prefix-stable, so only their equality matters: a change re-imports
/// the session in full.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CoveredBytes(Vec<u8>);

impl CoveredBytes {
    /// The bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Their length (`native_len`).
    pub fn len(&self) -> u64 {
        self.0.len() as u64
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Lowercase hex SHA-256 of all of them (`native_sha256`).
    pub fn sha256_hex(&self) -> String {
        sha256_hex(&self.0)
    }

    /// Lowercase hex SHA-256 of the first `len` of them, or of all of them
    /// when there are fewer (`native_prefix.sha256`).
    pub fn prefix_sha256_hex(&self, len: u64) -> String {
        let end = usize::try_from(len).map_or(self.0.len(), |len| len.min(self.0.len()));
        sha256_hex(&self.0[..end])
    }
}

impl std::fmt::Debug for CoveredBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CoveredBytes({} bytes)", self.0.len())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// Convert the native session file at `path` without writing anything.
///
/// Refuses what `ah session-file` refuses (Native-Session-Migration.md R2): a
/// SQLite file or a mostly non-JSON file given as a JSONL session, and a
/// session that yields no conversation event.
pub async fn convert_native_session(
    path: &Path,
    options: &ImportOptions,
) -> Result<ConvertedSession> {
    if !path.exists() {
        bail!("session file does not exist: {}", path.display());
    }
    if path.is_dir() {
        bail!(
            "expected one native session file, got directory {}; use `ah session-file list` first",
            path.display()
        );
    }
    let agent = match options.source_agent {
        Some(agent) => agent,
        None => create_watcher(path, None).await?.1,
    };
    let origin_host = options.origin_host.clone().unwrap_or_else(local_host_name);
    if source_layout(agent, path) == SourceLayout::Watcher {
        let session = read_native_session(
            path,
            NativeReadOptions {
                source_agent: Some(agent),
                ..NativeReadOptions::default()
            },
        )
        .await?;
        warn_skipped_lines(&session);
        let converted = convert_watcher_read(&session, origin_host);
        return require_conversation_events(converted, agent, path);
    }
    convert_source(agent, path, None, origin_host)
}

/// Convert a session that [`crate::session_file_cmd::read_native_session`] has already read, as
/// [`convert_native_session`] would, from the same source: the same file, or
/// the same session of a SQLite store. `ah session-file audit` dry-runs the
/// import this way, so it audits the pipeline the import uses.
pub(crate) fn convert_native_read(
    session: &NativeSessionRead,
    origin_host: String,
) -> Result<ConvertedSession> {
    if source_layout(session.source_agent, &session.path) == SourceLayout::Watcher {
        let converted = convert_watcher_read(session, origin_host);
        return require_conversation_events(converted, session.source_agent, &session.path);
    }
    convert_source(
        session.source_agent,
        &session.path,
        session.sqlite_session_id.as_deref(),
        origin_host,
    )
}

/// Convert the session `store_session_id` of the store at `path` (or the
/// session file at `path` when `None`) without writing anything, whatever
/// its layout: what `ah session import --upload` converts for each session
/// discovery plans (`crate::session_file_audit` discovery, as the audit
/// plans them).
///
/// Refuses what [`convert_native_session`] refuses.
pub async fn convert_planned_session(
    agent: SessionFileAgent,
    path: &Path,
    store_session_id: Option<&str>,
    origin_host: String,
) -> Result<ConvertedSession> {
    if source_layout(agent, path) == SourceLayout::Watcher {
        let session = read_native_session(
            path,
            NativeReadOptions {
                source_agent: Some(agent),
                sqlite_session_id: store_session_id,
                ..NativeReadOptions::default()
            },
        )
        .await?;
        let converted = convert_watcher_read(&session, origin_host);
        return require_conversation_events(converted, agent, path);
    }
    let path = path.to_path_buf();
    let store_session_id = store_session_id.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        convert_source(agent, &path, store_session_id.as_deref(), origin_host)
    })
    .await
    .context("the conversion task failed")?
}

/// Convert the session at `path` (in a SQLite store, the session
/// `store_session_id`, else the store's most recently updated one).
fn convert_source(
    agent: SessionFileAgent,
    path: &Path,
    store_session_id: Option<&str>,
    origin_host: String,
) -> Result<ConvertedSession> {
    let converted = match source_layout(agent, path) {
        SourceLayout::Lines(format) => convert_file_lines(agent, format, path, origin_host)?,
        SourceLayout::Store(store) => {
            convert_store(agent, store, path, store_session_id, origin_host)?
        }
        // `convert_native_session` and `convert_native_read` convert these
        // from the session reader's events before they get here.
        SourceLayout::Watcher => bail!(
            "{} sessions are converted from their reader's events",
            agent.as_str()
        ),
    };
    require_conversation_events(converted, agent, path)
}

/// Convert the JSONL file at `path` line by line, after the R2 refusals.
fn convert_file_lines(
    agent: SessionFileAgent,
    format: RecordFormat,
    path: &Path,
    origin_host: String,
) -> Result<ConvertedSession> {
    scan_jsonl_input(path, agent, &[])?;
    let mut bytes = std::fs::read(path)
        .with_context(|| format!("failed to read session file {}", path.display()))?;
    let (header, format, warnings) = line_header(agent, format, path, origin_host);
    let mut converted = convert_lines(&header, format, &bytes);
    converted.warnings.extend(warnings);
    bytes.truncate(usize::try_from(converted.stats.covered_bytes).unwrap_or(bytes.len()));
    converted.covered = CoveredBytes(bytes);
    Ok(converted)
}

/// Refuse a conversion that found no conversation event (R2).
fn require_conversation_events(
    converted: ConvertedSession,
    agent: SessionFileAgent,
    path: &Path,
) -> Result<ConvertedSession> {
    if converted.stats.mapped_events == 0 {
        if converted.recognized_records_only {
            return Err(EmptySession {
                agent,
                path: path.to_path_buf(),
                native_records: converted.stats.native_records,
            }
            .into());
        }
        return Err(NoConversationEvents {
            agent,
            path: path.to_path_buf(),
            native_records: converted.stats.native_records,
            unrecognized_records: converted.unrecognized_records,
        }
        .into());
    }
    Ok(converted)
}

/// Write `frames` to a new AHR file at `output`, which must not exist.
pub fn write_frames_to_ahr(frames: &[ImportFrame], output: &Path) -> Result<()> {
    if output.exists() {
        bail!(
            "refusing to overwrite existing AHR output {}; choose a different --output path",
            output.display()
        );
    }
    let mut writer = AhrWriter::create(output, WriterConfig::default())
        .with_context(|| format!("failed to create imported AHR {}", output.display()))?;
    for frame in frames {
        writer
            .append_record(frame.to_record())
            .with_context(|| format!("failed to append to imported AHR {}", output.display()))?;
    }
    writer
        .finalize()
        .with_context(|| format!("failed to finalize imported AHR {}", output.display()))
}

/// The sub-agent transcripts of the session file at `path`, which are
/// imported as sessions of their own: Claude Code's
/// `<session-id>/subagents/*.jsonl` next to `<session-id>.jsonl`, sorted.
/// Empty for other agents (see the module documentation) and for a file that
/// is itself a sub-agent transcript.
pub fn sub_agent_transcripts(agent: SessionFileAgent, path: &Path) -> Result<Vec<PathBuf>> {
    if agent != SessionFileAgent::ClaudeCode || claude_sub_agent_parent(path).is_some() {
        return Ok(Vec::new());
    }
    let Some(stem) = path.file_stem() else {
        return Ok(Vec::new());
    };
    let dir = path.with_file_name(stem).join("subagents");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to list {}", dir.display()));
        }
    };
    let mut transcripts = Vec::new();
    for entry in entries {
        let path = entry.with_context(|| format!("failed to list {}", dir.display()))?.path();
        if path.is_file() && path.extension().is_some_and(|extension| extension == "jsonl") {
            transcripts.push(path);
        }
    }
    transcripts.sort();
    Ok(transcripts)
}

/// This machine's host name, the default origin host.
pub fn local_host_name() -> String {
    gethostname::gethostname().to_string_lossy().trim().to_string()
}

// ---------------------------------------------------------------------------
// Session fields and the frame builder
// ---------------------------------------------------------------------------

/// The session fields a native record (or the path, or a side database)
/// states. `None` means "not stated here".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SessionFields {
    native_session_id: Option<String>,
    parent_native_session_id: Option<String>,
    parent_relation: Option<ParentRelation>,
    cwd: Option<String>,
    git_branch: Option<String>,
    agent_version: Option<String>,
    model: Option<String>,
    /// A pull request the session links (Claude Code `pr-link`): session
    /// metadata the index keeps (Fleet-Session-Archive.md §4), under the
    /// keys the session-file reader's `SessionInfo` uses
    /// (`ah_core::SESSION_INFO_PR_*`). Not provenance: a session may link
    /// several, and each is recorded where it appears.
    pull_request: Option<LinkedPullRequest>,
}

/// A linked pull request: its URL, and its number and repository when the
/// record names them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LinkedPullRequest {
    url: String,
    number: Option<u64>,
    repository: Option<String>,
}

impl SessionFields {
    /// The fields of `observed` that differ from `self`, applied to `self`.
    fn take_changes(&mut self, observed: &SessionFields) -> SessionFields {
        fn change(current: &mut Option<String>, observed: &Option<String>) -> Option<String> {
            match observed {
                Some(value) if current.as_ref() != Some(value) => {
                    *current = Some(value.clone());
                    Some(value.clone())
                }
                _ => None,
            }
        }
        let mut changes = SessionFields {
            native_session_id: change(&mut self.native_session_id, &observed.native_session_id),
            parent_native_session_id: change(
                &mut self.parent_native_session_id,
                &observed.parent_native_session_id,
            ),
            cwd: change(&mut self.cwd, &observed.cwd),
            git_branch: change(&mut self.git_branch, &observed.git_branch),
            agent_version: change(&mut self.agent_version, &observed.agent_version),
            model: change(&mut self.model, &observed.model),
            parent_relation: None,
            pull_request: match &observed.pull_request {
                Some(link) if self.pull_request.as_ref() != Some(link) => {
                    self.pull_request = Some(link.clone());
                    Some(link.clone())
                }
                _ => None,
            },
        };
        if changes.parent_native_session_id.is_some() {
            if observed.parent_relation.is_some() {
                self.parent_relation = observed.parent_relation;
            }
            changes.parent_relation = self.parent_relation;
        }
        changes
    }

    /// Fill every field `self` does not have yet from `observed`.
    fn fill_from(&mut self, observed: &SessionFields) {
        fn fill(current: &mut Option<String>, observed: &Option<String>) {
            if current.is_none() {
                current.clone_from(observed);
            }
        }
        fill(&mut self.native_session_id, &observed.native_session_id);
        if self.parent_native_session_id.is_none() && observed.parent_native_session_id.is_some() {
            self.parent_native_session_id.clone_from(&observed.parent_native_session_id);
            self.parent_relation = observed.parent_relation;
        }
        fill(&mut self.cwd, &observed.cwd);
        fill(&mut self.git_branch, &observed.git_branch);
        fill(&mut self.agent_version, &observed.agent_version);
        fill(&mut self.model, &observed.model);
    }

    fn is_empty(&self) -> bool {
        *self == SessionFields::default()
    }

    /// The fields as `(key, value)` pairs, in a fixed order.
    fn entries(&self) -> Vec<(&'static str, Value)> {
        let mut entries = Vec::new();
        let mut push = |key, value: &Option<String>| {
            if let Some(value) = value {
                entries.push((key, json!(value)));
            }
        };
        push("native_session_id", &self.native_session_id);
        push("parent_native_session_id", &self.parent_native_session_id);
        push("cwd", &self.cwd);
        push("git_branch", &self.git_branch);
        push("agent_version", &self.agent_version);
        push("model", &self.model);
        if let Some(relation) = self.parent_relation {
            entries.push((
                "parent_relation",
                match relation {
                    ParentRelation::SubAgent => "sub_agent",
                    ParentRelation::Fork => "fork",
                }
                .into(),
            ));
        }
        if let Some(link) = &self.pull_request {
            entries.push((SESSION_INFO_PR_URL, json!(link.url)));
            if let Some(number) = link.number {
                entries.push((SESSION_INFO_PR_NUMBER, json!(number)));
            }
            if let Some(repository) = &link.repository {
                entries.push((SESSION_INFO_PR_REPOSITORY, json!(repository)));
            }
        }
        entries
    }
}

/// What the conversion knows before it reads the first record.
struct ImportHeader {
    agent: SessionFileAgent,
    native_path: PathBuf,
    origin_host: String,
    /// The session ID by the per-agent path rule (R3), the fallback when the
    /// native metadata names none.
    path_session_id: Option<String>,
    /// Fields known from the path or a side database: they go in frame 1.
    known: SessionFields,
    /// When the session started, for a format whose records carry no
    /// timestamps (Grok's `summary.json`): the timestamp of records before
    /// the first one that has its own.
    start_timestamp: Option<DateTime<Utc>>,
}

/// Builds the frames of one conversion, in order.
struct FrameBuilder {
    frames: Vec<ImportFrame>,
    stats: ImportStats,
    /// The session fields as the frames so far state them.
    current: SessionFields,
    /// The first value of each field (the provenance).
    first: SessionFields,
    /// The latest native timestamp seen, carried to records without one.
    last_timestamp: Option<DateTime<Utc>>,
    first_record_at: Option<DateTime<Utc>>,
    last_record_at: Option<DateTime<Utc>>,
    /// Tool names by call ID, so a result names its call's tool.
    tool_names: HashMap<String, String>,
    header_pending: Option<Map<String, Value>>,
    /// Problems the conversion went on past (a frame cut down to
    /// [`MAX_FRAME_PAYLOAD_BYTES`]).
    warnings: Vec<String>,
    /// Records carried raw because the converter does not know them (not
    /// JSON, an unknown type, a shape the parser rejects), less those the
    /// format carries raw by design ([`RecordProjection::carried_by_design`]).
    unrecognized_records: u64,
    /// Records of the user's input that mapped to no event
    /// ([`RecordProjection::unconverted_input`]): a session holding one is
    /// never empty.
    unconverted_inputs: u64,
    /// Records that projected to a session header (a Codex `session_meta`).
    session_headers: u64,
}

impl FrameBuilder {
    /// A builder whose first frame will be the session header: the fields
    /// known up front, and the provenance only the importer knows.
    fn new(header: &ImportHeader) -> Self {
        let mut known = header.known.clone();
        if known.native_session_id.is_none() {
            known.native_session_id.clone_from(&header.path_session_id);
        }
        let mut extension = Map::new();
        extension.insert("converter_version".into(), json!(CONVERTER_VERSION));
        extension.insert("agent".into(), json!(header.agent.as_str()));
        extension.insert("origin_host".into(), json!(header.origin_host));
        extension.insert(
            "native_path".into(),
            json!(header.native_path.to_string_lossy()),
        );
        let mut current = SessionFields::default();
        let changes = current.take_changes(&known);
        for (key, value) in changes.entries() {
            extension.insert(key.into(), json!(value));
        }
        let mut first = SessionFields::default();
        first.fill_from(&header.known);
        Self {
            frames: Vec::new(),
            stats: ImportStats::default(),
            current,
            first,
            last_timestamp: header.start_timestamp,
            first_record_at: None,
            last_record_at: None,
            tool_names: HashMap::new(),
            header_pending: Some(extension),
            warnings: Vec::new(),
            unrecognized_records: 0,
            unconverted_inputs: 0,
            session_headers: 0,
        }
    }

    /// The timestamp of a record: its own, else the latest earlier one.
    fn record_timestamp(&mut self, own: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        if let Some(timestamp) = own {
            self.last_timestamp = Some(timestamp);
            self.first_record_at =
                Some(self.first_record_at.map_or(timestamp, |t| t.min(timestamp)));
            self.last_record_at = Some(self.last_record_at.map_or(timestamp, |t| t.max(timestamp)));
        }
        self.last_timestamp
    }

    /// Add the frames of one native record.
    fn push_record(&mut self, timestamp: Option<DateTime<Utc>>, projection: RecordProjection) {
        self.stats.native_records += 1;
        let timestamp = self.record_timestamp(timestamp);
        self.first.fill_from(&projection.fields);
        let changes = self.current.take_changes(&projection.fields);
        // Frame 1 is written with the first record, so it also holds what
        // that record states (a Claude Code transcript has no header: its
        // first record names the session and its cwd). It still depends on
        // the first record alone, so the conversion stays prefix-stable.
        let header = self.header_pending.take();
        let first_record = header.is_some();
        if header.is_some() || !changes.is_empty() {
            let mut extension = header.unwrap_or_default();
            for (key, value) in changes.entries() {
                extension.insert(key.into(), json!(value));
            }
            self.push_session_info(timestamp, extension);
        }
        // Frame 2, with the first record as well: it depends on that record
        // alone, like frame 1.
        if first_record {
            self.push_account_handoff(timestamp, projection.repository.as_deref());
        }

        let mut mapped = 0usize;
        let mut understood = projection.understood;
        for (ordinal, entry) in projection.entries.iter().enumerate() {
            if matches!(entry, SessionEntryType::Unknown { .. }) {
                continue;
            }
            understood = true;
            if let Some(event) =
                self.entry_event(entry, timestamp, projection.record_offset, ordinal)
            {
                self.push_event(timestamp, &event, None);
                self.stats.mapped_events += 1;
                mapped += 1;
            }
        }
        let reason = match projection.raw_reason {
            Some(reason) => Some(reason),
            None if mapped == 0 && !understood => Some(RawRecordReason::NotUnderstood),
            None if mapped == 0 => Some(RawRecordReason::NoSessionEvent),
            None => None,
        };
        if projection.names_session {
            self.session_headers += 1;
        }
        if mapped == 0 && projection.unconverted_input {
            self.unconverted_inputs += 1;
        }
        if let Some(reason) = reason {
            if reason == RawRecordReason::NotJson {
                self.stats.unparseable_records += 1;
            }
            if matches!(
                reason,
                RawRecordReason::NotJson | RawRecordReason::NotUnderstood
            ) && !projection.carried_by_design
            {
                self.unrecognized_records += 1;
            }
            let mut extension = Map::new();
            extension.insert("record".into(), json!(NATIVE_RECORD));
            extension.insert("native_type".into(), json!(projection.record_type));
            extension.insert("reason".into(), json!(reason));
            let event = SessionEvent::log(
                SessionLogLevel::Debug,
                projection.raw_text,
                None,
                timestamp_ms(timestamp),
            );
            self.push_event(timestamp, &event, Some(extension));
            self.stats.raw_records += 1;
        }
    }

    fn push_session_info(
        &mut self,
        timestamp: Option<DateTime<Utc>>,
        mut extension: Map<String, Value>,
    ) {
        let summary = extension
            .iter()
            .map(|(key, value)| match value {
                Value::String(text) => format!("{key}={text}"),
                other => format!("{key}={other}"),
            })
            .collect::<Vec<_>>()
            .join(" ");
        extension.insert("record".into(), json!(SESSION_INFO_RECORD));
        let event = SessionEvent::log(
            SessionLogLevel::Info,
            format!("native session metadata: {summary}"),
            None,
            timestamp_ms(timestamp),
        );
        self.push_event(timestamp, &event, Some(extension));
        self.stats.session_info_records += 1;
    }

    /// Frame 2: the account handoff of a session that ran under no Agent
    /// Harbor account (no associated account, no allow-list, an empty
    /// exposure set), with the import's workspace facts
    /// (`specs/Fleet-Session-Archive.md` §3 "The frames of an imported
    /// session"): the repository the native file names for the session's
    /// working directory, if any, and a view that is the whole workspace,
    /// since no Agent Harbor workspace parked anything. The repository is
    /// recorded as repository identity, without URL credentials
    /// ([`ah_rest_api_contract::redact_remote_url`]); a name that is not a
    /// URL the redaction can read is left out.
    fn push_account_handoff(&mut self, timestamp: Option<DateTime<Utc>>, repository: Option<&str>) {
        let handoff = ah_rest_api_contract::SwitchOsAccountHandoff {
            workspace_facts: Some(ah_domain_types::WorkspaceFacts {
                repositories: repository
                    .and_then(ah_rest_api_contract::redact_remote_url)
                    .into_iter()
                    .collect(),
                view_is_subset: false,
            }),
            ..ah_rest_api_contract::SwitchOsAccountHandoff::default()
        };
        let event = SessionEvent::session_account_handoff(&handoff, timestamp_ms(timestamp));
        self.push_event(timestamp, &event, None);
        self.stats.account_handoff_records += 1;
    }

    fn push_event(
        &mut self,
        timestamp: Option<DateTime<Utc>>,
        event: &SessionEvent,
        extension: Option<Map<String, Value>>,
    ) {
        let payload = session_event_payload(event, extension);
        let seq = u32::try_from(self.frames.len() + 1).unwrap_or(u32::MAX);
        let mut kind_tag = session_event_kind_tag(event);
        let payload = if payload.len() <= MAX_FRAME_PAYLOAD_BYTES {
            payload
        } else {
            self.warnings.push(format!(
                "frame {seq} was {} bytes, over the {MAX_FRAME_PAYLOAD_BYTES}-byte frame bound: \
                 cut down, and marked `{IMPORT_EXTENSION_FIELD}.{TRUNCATED_FIELD}`",
                payload.len()
            ));
            match bound_payload_to(&payload, MAX_FRAME_PAYLOAD_BYTES) {
                Some(bounded) => bounded,
                None => {
                    // Not cut down by shortening its strings (a payload of
                    // many small values): carried as a raw record of its own
                    // first bytes instead.
                    let (fallback, bounded) =
                        oversized_payload_record(&payload, timestamp, MAX_FRAME_PAYLOAD_BYTES);
                    kind_tag = session_event_kind_tag(&fallback);
                    bounded
                }
            }
        };
        self.frames.push(ImportFrame {
            seq,
            timestamp_ns: timestamp_ns(timestamp),
            kind_tag,
            payload,
        });
    }

    /// The `SessionEvent` of one mapped entry, or `None` for an entry that
    /// carries no conversation content (an empty message, a session header).
    fn entry_event(
        &mut self,
        entry: &SessionEntryType,
        timestamp: Option<DateTime<Utc>>,
        record_offset: u64,
        ordinal: usize,
    ) -> Option<SessionEvent> {
        let ms = timestamp_ms(timestamp);
        match entry {
            SessionEntryType::UserMessage { content } => (!content.trim().is_empty()).then(|| {
                SessionEvent::user_input(
                    content.clone(),
                    "text",
                    None,
                    Some(NATIVE_SESSION_USER.into()),
                    ms,
                )
            }),
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => (!content.trim().is_empty()).then(|| {
                SessionEvent::thought(
                    content.clone(),
                    is_thinking.then(|| THINKING_REASONING.to_string()),
                    ms,
                )
            }),
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                // A call without a native ID gets one derived from its
                // position in the file, so it is the same on every import.
                let id = tool_id
                    .clone()
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| format!("import:{record_offset}:{ordinal}"));
                self.tool_names.insert(id.clone(), tool_name.clone());
                Some(SessionEvent::tool_use(
                    tool_name.clone(),
                    args.to_string(),
                    id,
                    SessionToolStatus::Started,
                    ms,
                ))
            }
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                let tool_name = self
                    .tool_names
                    .get(tool_id)
                    .cloned()
                    .unwrap_or_else(|| UNKNOWN_TOOL_NAME.to_string());
                let status = if *is_error {
                    SessionToolStatus::Failed
                } else {
                    SessionToolStatus::Completed
                };
                Some(SessionEvent::tool_result(
                    tool_name,
                    content.clone(),
                    tool_id.clone(),
                    status,
                    ms,
                ))
            }
            SessionEntryType::SessionHeader { .. } | SessionEntryType::Unknown { .. } => None,
        }
    }

    fn finish(
        self,
        header: &ImportHeader,
        mode: ConversionMode,
        prefix_stable: bool,
    ) -> ConvertedSession {
        let native_session_id = self
            .first
            .native_session_id
            .clone()
            .or_else(|| header.path_session_id.clone())
            .unwrap_or_default();
        let provenance = ImportProvenance {
            agent: header.agent,
            agent_version: self.first.agent_version,
            model: self.first.model,
            cwd: self.first.cwd,
            git_branch: self.first.git_branch,
            native_session_id,
            native_path: header.native_path.clone(),
            parent_native_session_id: self.first.parent_native_session_id,
            parent_relation: self.first.parent_relation,
            origin_host: header.origin_host.clone(),
            converter_version: CONVERTER_VERSION,
            first_record_at: self.first_record_at,
            last_record_at: self.last_record_at,
        };
        ConvertedSession {
            provenance,
            mode,
            prefix_stable,
            frames: self.frames,
            stats: self.stats,
            warnings: self.warnings,
            covered: CoveredBytes::default(),
            recognized_records_only: false,
            unrecognized_records: self.unrecognized_records,
        }
    }
}

/// `event` as JSON, with `extension` under [`IMPORT_EXTENSION_FIELD`].
fn session_event_payload(event: &SessionEvent, extension: Option<Map<String, Value>>) -> Vec<u8> {
    let mut value = serde_json::to_value(event).unwrap_or_else(|_| json!({}));
    if let (Some(extension), Some(object)) = (extension, value.as_object_mut()) {
        object.insert(IMPORT_EXTENSION_FIELD.into(), Value::Object(extension));
    }
    // Serializing a `Value` cannot fail: its map keys are strings.
    serde_json::to_vec(&value).unwrap_or_default()
}

/// The most string values [`bound_payload_to`] shortens before it gives up
/// on a payload (each round shortens the longest one).
const MAX_TRUNCATION_ROUNDS: usize = 16;

/// `payload` (a `SessionEvent` JSON object) cut down to at most `limit` bytes,
/// keeping its event: the longest string values are shortened, at a character
/// boundary, and end with [`TRUNCATION_NOTE`], until the payload fits; the
/// extension object then records the cut ([`TRUNCATED_FIELD`]). A tool output,
/// message or raw record of any size so becomes a frame of the same event
/// with the start of its text. `None` when shortening
/// [`MAX_TRUNCATION_ROUNDS`] strings does not make it fit (or it is not a
/// JSON object); [`oversized_payload_record`] then carries it.
fn bound_payload_to(payload: &[u8], limit: usize) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(payload).ok()?;
    if !value.is_object() {
        return None;
    }
    let original_sha256 = sha256_hex(payload);
    let mut fields: Vec<String> = Vec::new();
    for _ in 0..=MAX_TRUNCATION_ROUNDS {
        if !fields.is_empty() {
            let marker = json!({
                "original_bytes": payload.len(),
                "original_sha256": original_sha256,
                "fields": fields,
            });
            let object = value.as_object_mut()?;
            let extension = object
                .entry(IMPORT_EXTENSION_FIELD)
                .or_insert_with(|| Value::Object(Map::new()));
            extension.as_object_mut()?.insert(TRUNCATED_FIELD.into(), marker);
            let bytes = serde_json::to_vec(&value).ok()?;
            if bytes.len() <= limit {
                return Some(bytes);
            }
        }
        if fields.len() == MAX_TRUNCATION_ROUNDS {
            break;
        }
        let size = serde_json::to_vec(&value).ok()?.len();
        let (pointer, longest) = longest_string(&value, "")?;
        // Cutting `n` bytes of a string shortens its JSON by at least `n`
        // (escapes only lengthen it); the marker's growth is covered by the
        // next round.
        let excess = size.saturating_sub(limit) + TRUNCATION_NOTE.len() + 256;
        let text = value.pointer_mut(&pointer)?;
        let Value::String(text) = text else {
            return None;
        };
        if longest == 0 {
            return None;
        }
        let mut keep = text.len().saturating_sub(excess);
        while !text.is_char_boundary(keep) {
            keep -= 1;
        }
        text.truncate(keep);
        text.push_str(TRUNCATION_NOTE);
        if !fields.contains(&pointer) {
            fields.push(pointer);
        }
    }
    None
}

/// The JSON pointer and length of the longest string value in `value` (the
/// import's own extension object excluded), if any.
fn longest_string(value: &Value, pointer: &str) -> Option<(String, usize)> {
    match value {
        Value::String(text) => Some((pointer.to_string(), text.len())),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| longest_string(item, &format!("{pointer}/{index}")))
            .max_by_key(|(_, len)| *len),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| !(pointer.is_empty() && key.as_str() == IMPORT_EXTENSION_FIELD))
            .filter_map(|(key, item)| {
                let escaped = key.replace('~', "~0").replace('/', "~1");
                longest_string(item, &format!("{pointer}/{escaped}"))
            })
            .max_by_key(|(_, len)| *len),
        _ => None,
    }
}

/// A payload [`bound_payload_to`] could not cut down, as a raw record: a
/// `debug` `Log` event whose message is the payload's first bytes (at most
/// half of `limit`, less 4 KiB, at a character boundary: JSON escaping at most
/// doubles them, and the 4 KiB hold the rest), with the extension object of a
/// raw record (`"native_type": "oversized_payload"`, `"reason":
/// "not_understood"`) and [`TRUNCATED_FIELD`].
fn oversized_payload_record(
    payload: &[u8],
    timestamp: Option<DateTime<Utc>>,
    limit: usize,
) -> (SessionEvent, Vec<u8>) {
    let text = String::from_utf8_lossy(payload);
    let mut keep = (limit / 2).saturating_sub(4096).min(text.len());
    while !text.is_char_boundary(keep) {
        keep -= 1;
    }
    let event = SessionEvent::log(
        SessionLogLevel::Debug,
        format!("{}{TRUNCATION_NOTE}", &text[..keep]),
        None,
        timestamp_ms(timestamp),
    );
    let mut extension = Map::new();
    extension.insert("record".into(), json!(NATIVE_RECORD));
    extension.insert("native_type".into(), json!("oversized_payload"));
    extension.insert("reason".into(), json!(RawRecordReason::NotUnderstood));
    extension.insert(
        TRUNCATED_FIELD.into(),
        json!({
            "original_bytes": payload.len(),
            "original_sha256": sha256_hex(payload),
            "fields": ["/message"],
        }),
    );
    let bytes = session_event_payload(&event, Some(extension));
    (event, bytes)
}

fn timestamp_ms(timestamp: Option<DateTime<Utc>>) -> u64 {
    timestamp.map_or(0, |timestamp| {
        u64::try_from(timestamp.timestamp_millis()).unwrap_or(0)
    })
}

fn timestamp_ns(timestamp: Option<DateTime<Utc>>) -> u64 {
    timestamp
        .and_then(|timestamp| timestamp.timestamp_nanos_opt())
        .map_or(0, |ns| u64::try_from(ns).unwrap_or(0))
}

/// A Unix time in seconds (an integer or a fraction), as Goose writes it.
fn unix_seconds(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let seconds = value?.as_f64()?;
    let nanos = (seconds * 1e9).round();
    // Out of the range `DateTime` represents, or not a number: unknown.
    (nanos.is_finite() && nanos.abs() < 9.2e18)
        .then(|| DateTime::from_timestamp_nanos(nanos as i64))
}

/// A Unix time in milliseconds, as OpenCode writes it.
fn unix_millis(value: Option<&Value>) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(value?.as_i64()?)
}

/// An RFC 3339 timestamp (every format this module reads writes RFC 3339
/// strings: Claude Code `timestamp`, Codex `timestamp`, AntiGravity
/// `created_at`; <https://www.rfc-editor.org/rfc/rfc3339>).
fn parse_timestamp(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let text = value?.as_str()?;
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Record-by-record conversion
// ---------------------------------------------------------------------------

/// How one native record is read: the agent's record format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordFormat {
    ClaudeCode {
        sub_agent: bool,
    },
    Codex,
    /// A transcript line, or a trajectory-store step rendered as one.
    AntiGravity,
    Gemini,
    Qwen,
    Copilot,
    Grok,
    /// Goose's JSONL session (a header line, then messages).
    GooseJsonl,
    /// A record of a Goose `sessions.db` session ([`store_records`]).
    GooseStore,
    /// A record of an OpenCode session, from either store ([`store_records`]).
    OpenCodeStore,
}

/// A store whose sessions are not one JSONL file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreKind {
    GooseSqlite,
    OpenCodeSqlite,
    OpenCodeStorage,
    /// `conversations/<id>.db` or `.pb`, for a conversation with no transcript.
    AntiGravityTrajectory,
}

/// Where a session's records come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceLayout {
    /// The lines of one JSONL file.
    Lines(RecordFormat),
    /// The records of a store, read whole ([`convert_store`]).
    Store(StoreKind),
    /// The events of the agent's session reader ([`convert_watcher_read`]).
    Watcher,
}

fn source_layout(agent: SessionFileAgent, path: &Path) -> SourceLayout {
    let sqlite = path.extension().is_some_and(|extension| extension == "db");
    match agent {
        SessionFileAgent::ClaudeCode => {
            SourceLayout::Lines(RecordFormat::ClaudeCode { sub_agent: false })
        }
        SessionFileAgent::Codex => SourceLayout::Lines(RecordFormat::Codex),
        SessionFileAgent::Gemini if reads_jsonl(agent, path) => {
            SourceLayout::Lines(RecordFormat::Gemini)
        }
        // A pre-0.4x Gemini CLI session: one JSON document, read whole.
        SessionFileAgent::Gemini => SourceLayout::Watcher,
        SessionFileAgent::Qwen => SourceLayout::Lines(RecordFormat::Qwen),
        SessionFileAgent::Copilot => SourceLayout::Lines(RecordFormat::Copilot),
        SessionFileAgent::Grok => SourceLayout::Lines(RecordFormat::Grok),
        SessionFileAgent::AntiGravity if reads_jsonl(agent, path) => {
            SourceLayout::Lines(RecordFormat::AntiGravity)
        }
        SessionFileAgent::AntiGravity => SourceLayout::Store(StoreKind::AntiGravityTrajectory),
        SessionFileAgent::Goose if sqlite => SourceLayout::Store(StoreKind::GooseSqlite),
        SessionFileAgent::Goose => SourceLayout::Lines(RecordFormat::GooseJsonl),
        SessionFileAgent::Opencode if sqlite => SourceLayout::Store(StoreKind::OpenCodeSqlite),
        SessionFileAgent::Opencode => SourceLayout::Store(StoreKind::OpenCodeStorage),
        SessionFileAgent::Cursor
        | SessionFileAgent::CopilotChat
        | SessionFileAgent::Windsurf
        | SessionFileAgent::Zed => SourceLayout::Watcher,
        // A line may be a transaction frame of several records; the reader
        // unwraps it ([`ah_agents::session_watchers::muse`]).
        SessionFileAgent::Muse => SourceLayout::Watcher,
        // One SQLite store with OpenCode's message/part schema, read through
        // the ZCode watcher ([`ah_agents::session_watchers::zcode`]).
        SessionFileAgent::Zcode => SourceLayout::Watcher,
        // One `messages.jsonl` per session, read through the MiniMax Code
        // watcher ([`ah_agents::session_watchers::minimax_code`]).
        SessionFileAgent::MinimaxCode => SourceLayout::Watcher,
    }
}

/// The parent session ID of a Claude Code sub-agent transcript,
/// `<session-id>/subagents/<file>.jsonl`, or `None` for another path.
fn claude_sub_agent_parent(path: &Path) -> Option<String> {
    let subagents = path.parent()?;
    if subagents.file_name()? != "subagents" {
        return None;
    }
    let parent = subagents.parent()?.file_name()?.to_str()?.trim();
    (!parent.is_empty()).then(|| parent.to_string())
}

/// The header of a line conversion, the record format refined by the path
/// (a Claude Code sub-agent transcript), and any warnings reading it
/// produced.
fn line_header(
    agent: SessionFileAgent,
    format: RecordFormat,
    path: &Path,
    origin_host: String,
) -> (ImportHeader, RecordFormat, Vec<String>) {
    let mut known = SessionFields::default();
    let mut start_timestamp = None;
    let mut warnings = Vec::new();
    let mut format = format;
    match format {
        RecordFormat::ClaudeCode { .. } => {
            if let Some(parent) = claude_sub_agent_parent(path) {
                format = RecordFormat::ClaudeCode { sub_agent: true };
                known.parent_native_session_id = Some(parent);
                known.parent_relation = Some(ParentRelation::SubAgent);
            }
        }
        RecordFormat::AntiGravity => {
            // The transcript names neither the conversation nor its
            // workspace; the conversation database does (R3, R4).
            if let Some(database) = agy_source::database_of_transcript(path) {
                let identity = SourceIdentity::default().with_agy_database(&database);
                known.native_session_id = identity.metadata_session_id;
                if let [cwd] = identity.metadata_cwds.as_slice() {
                    known.cwd = Some(cwd.to_string_lossy().into_owned());
                }
                warnings.extend(identity.warnings);
            }
        }
        RecordFormat::Grok => {
            // `chat_history.jsonl` records carry no session fields and no
            // timestamps; the session's `summary.json` beside it does
            // (`docs/research/Grok-Session-File-Format.md`).
            let summary = path.with_file_name("summary.json");
            match std::fs::read(&summary) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(summary) => {
                        known.native_session_id = non_empty_str(summary.pointer("/info/id"));
                        known.cwd = non_empty_str(summary.pointer("/info/cwd"));
                        known.model = non_empty_str(summary.get("current_model_id"));
                        start_timestamp = parse_timestamp(summary.get("created_at"));
                    }
                    Err(error) => warnings.push(format!(
                        "{} is not JSON ({error}); the session's id, cwd, model and start time \
                         are not known",
                        summary.display()
                    )),
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    warnings.push(format!("failed to read {}: {error}", summary.display()))
                }
            }
        }
        _ => {}
    }
    let header = ImportHeader {
        agent,
        native_path: path.to_path_buf(),
        origin_host,
        path_session_id: session_identity::path_session_id(&agent.to_agent_type(), path),
        known,
        start_timestamp,
    };
    (header, format, warnings)
}

/// Convert the covered bytes of `bytes` line by line.
fn convert_lines(header: &ImportHeader, format: RecordFormat, bytes: &[u8]) -> ConvertedSession {
    let covered_len = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |index| index + 1);
    let mut builder = FrameBuilder::new(header);
    builder.stats.covered_bytes = covered_len as u64;
    builder.stats.uncovered_tail_bytes = (bytes.len() - covered_len) as u64;

    let mut context = RecordContext::new(&header.native_path);
    let mut offset = 0usize;
    for raw_line in bytes[..covered_len].split_inclusive(|byte| *byte == b'\n') {
        let line_offset = offset as u64;
        offset += raw_line.len();
        let text = String::from_utf8_lossy(raw_line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let (timestamp, projection) = project_record(&mut context, format, line_offset, text);
        builder.push_record(timestamp, projection);
    }
    // A file of no bytes, which the agent created and never wrote, has no
    // record at all: an empty session in every format
    // (`specs/Native-Session-Migration.md` R2), as the audit counts it. A
    // file whose only line has no newline yet is not empty: that record is
    // still being written.
    let recognized_records_only = bytes.is_empty()
        || (builder.unrecognized_records == 0
            && builder.unconverted_inputs == 0
            && match format {
                RecordFormat::ClaudeCode { .. } => builder.stats.native_records > 0,
                // A Codex rollout says what it is in its `session_meta` header,
                // as `holds_recognized_records` requires of a read.
                RecordFormat::Codex => builder.session_headers > 0,
                // The Grok reader converts or names a reason for every record
                // type it knows and hands any other on as `Unknown`
                // (`GrokSessionWatcher::no_event_reason`), so a transcript whose
                // every record was understood and none converted is an empty
                // session: Grok 1.0.77 writes `chat_history.jsonl` with its
                // `system` record when a session starts, and the skill and memory
                // listing (a synthetic `system_reminder` user record) right after
                // it, before the user's first prompt (FSA2m, m1-mini).
                RecordFormat::Grok => builder.stats.native_records > 0,
                // Gemini CLI's reader converts every record shape Gemini CLI
                // writes, names a reason for each that converts to no event and
                // hands any other on as `Unknown` (`GeminiRecordReader::read`).
                // The file must start with its metadata record, which says it is
                // a Gemini CLI session: one of that record alone is what Gemini
                // CLI writes for a session that never got a prompt (FSA8,
                // high-mem-server).
                RecordFormat::Gemini => builder.session_headers > 0,
                // No other line format's record vocabulary is pinned yet.
                _ => false,
            });
    let mut converted = builder.finish(header, ConversionMode::Lines, true);
    converted.recognized_records_only = recognized_records_only;
    converted
}

/// Convert the session `session_id` (else the most recently updated one) of
/// the store at `path` record by record ([`store_records`], and for
/// AntiGravity [`agy_trajectory::read_store`]).
///
/// Not prefix-stable: OpenCode and AntiGravity update records in place, so a
/// session whose store changed is re-imported in full (§3 "Native-file
/// check").
fn convert_store(
    agent: SessionFileAgent,
    store: StoreKind,
    path: &Path,
    session_id: Option<&str>,
    origin_host: String,
) -> Result<ConvertedSession> {
    let mut known = SessionFields::default();
    let mut warnings = Vec::new();
    let read_failed = || format!("failed to read the session records of {}", path.display());
    let no_session = || match session_id {
        Some(id) => anyhow!("{} holds no session {id}", path.display()),
        None => anyhow!("{} holds no session", path.display()),
    };
    let (format, records): (RecordFormat, Vec<String>) = match store {
        StoreKind::GooseSqlite | StoreKind::OpenCodeSqlite | StoreKind::OpenCodeStorage => {
            let read = match store {
                StoreKind::GooseSqlite => store_records::goose_sqlite_records(path, session_id)
                    .with_context(read_failed)?,
                StoreKind::OpenCodeSqlite => {
                    store_records::opencode_sqlite_records(path, session_id)
                        .with_context(read_failed)?
                }
                _ => Some(store_records::opencode_storage_records(path).with_context(read_failed)?),
            }
            .ok_or_else(no_session)?;
            known.native_session_id = Some(read.session_id);
            let format = if store == StoreKind::GooseSqlite {
                RecordFormat::GooseStore
            } else {
                RecordFormat::OpenCodeStore
            };
            (format, read.records.iter().map(Value::to_string).collect())
        }
        StoreKind::AntiGravityTrajectory => {
            let read = agy_trajectory::read_store(path).with_context(read_failed)?;
            known.native_session_id = read.conversation_id;
            if AgyStoreKind::of_path(path) == Some(AgyStoreKind::Database) {
                let identity = SourceIdentity::default().with_agy_database(path);
                if known.native_session_id.is_none() {
                    known.native_session_id = identity.metadata_session_id;
                }
                if let [cwd] = identity.metadata_cwds.as_slice() {
                    known.cwd = Some(cwd.to_string_lossy().into_owned());
                }
                warnings.extend(identity.warnings);
            }
            (
                RecordFormat::AntiGravity,
                read.records.into_iter().map(|record| record.json).collect(),
            )
        }
    };
    let header = ImportHeader {
        agent,
        native_path: path.to_path_buf(),
        origin_host,
        path_session_id: session_identity::path_session_id(&agent.to_agent_type(), path),
        known,
        start_timestamp: None,
    };
    let mut builder = FrameBuilder::new(&header);
    let mut context = RecordContext::new(path);
    let mut offset = 0u64;
    for record in &records {
        let (timestamp, projection) = project_record(&mut context, format, offset, record);
        builder.push_record(timestamp, projection);
        // The covered bytes of a store session are its records as JSON Lines.
        offset += record.len() as u64 + 1;
    }
    builder.stats.covered_bytes = offset;
    let mut converted = builder.finish(&header, ConversionMode::StoreRecords, false);
    converted.warnings = warnings;
    // The store was read and holds the session, with no record of it: an
    // AntiGravity conversation whose trajectory never got a step.
    converted.recognized_records_only = records.is_empty();
    let mut covered = Vec::with_capacity(usize::try_from(offset).unwrap_or_default());
    for record in &records {
        covered.extend_from_slice(record.as_bytes());
        covered.push(b'\n');
    }
    converted.covered = CoveredBytes(covered);
    Ok(converted)
}

/// What one native record converts to, before frames are numbered.
struct RecordProjection {
    /// The record's offset in the covered bytes, for IDs derived from
    /// position.
    record_offset: u64,
    /// The session fields the record states.
    fields: SessionFields,
    /// The record's mappable entries, in record order.
    entries: Vec<SessionEntryType>,
    /// The converter knows the record type (even if nothing maps).
    understood: bool,
    /// Set when the record must be carried raw whatever the entries are.
    raw_reason: Option<RawRecordReason>,
    /// The native record type (`type`), for the raw record.
    record_type: Option<String>,
    /// The native record, verbatim.
    raw_text: String,
    /// The record projected to a session header.
    names_session: bool,
    /// The repository the record names for the session's working directory
    /// (a Codex `session_meta`'s or a Zed thread header's
    /// `git.repository_url`), as written.
    repository: Option<String>,
    /// The parser hands the record on only as an `Unknown` event on purpose
    /// (a Codex `task_complete`, say): the format writes it, and the
    /// converter carries it raw by design, so it does not make the file
    /// suspect (Native-Session-Migration.md R2, "Records not converted by
    /// design").
    carried_by_design: bool,
    /// The record holds the user's input though the parser projects it to
    /// no event (a Codex prompt of images only, or the UI copy of a prompt
    /// whose `response_item` is missing): a prompt the conversion lost, so
    /// the session is not empty (Native-Session-Migration.md R2).
    unconverted_input: bool,
}

impl RecordProjection {
    fn new(record_offset: u64, raw_text: &str) -> Self {
        Self {
            record_offset,
            fields: SessionFields::default(),
            entries: Vec::new(),
            understood: false,
            raw_reason: None,
            record_type: None,
            raw_text: raw_text.to_string(),
            names_session: false,
            repository: None,
            carried_by_design: false,
            unconverted_input: false,
        }
    }

    /// Take the entries a shared parser projected the record to. The record
    /// is understood unless the parser could only say it does not know it
    /// (`SessionEntryType::Unknown`); a known record may project to nothing.
    /// A session header among them states the session's fields.
    fn take_entries(&mut self, entries: Vec<SessionEntryType>) {
        self.understood =
            !entries.iter().any(|entry| matches!(entry, SessionEntryType::Unknown { .. }));
        for entry in &entries {
            if let SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } = entry
            {
                self.names_session = true;
                let fields = &mut self.fields;
                fields.native_session_id =
                    Some(session_id.trim().to_string()).filter(|id| !id.is_empty());
                fields.cwd = Some(cwd.trim().to_string()).filter(|cwd| !cwd.is_empty());
                fields.model = non_empty_str(metadata.get("model"));
                // Copilot's `session.start` names its version and branch
                // (`copilotVersion`, `context.branch`); its `version` is the
                // schema version, a number, which `non_empty_str` skips.
                fields.agent_version = non_empty_str(metadata.get("copilotVersion"))
                    .or_else(|| non_empty_str(metadata.get("version")));
                fields.git_branch = non_empty_str(metadata.pointer("/context/branch"));
                // A header that names the repository of its working
                // directory (a Zed thread's `git`, an older Codex rollout's
                // `SessionMetaWithGit`).
                if let Some(repository) = non_empty_str(metadata.pointer("/git/repository_url")) {
                    self.repository = Some(repository);
                }
            }
        }
        self.entries = entries;
    }

    /// [`Self::take_entries`] of the events a watcher's parser returned.
    fn take_events(&mut self, events: Vec<SessionFileEvent>) {
        self.take_entries(events.into_iter().map(|event| event.entry_type).collect());
    }

    /// Keep the record whole as well when some of it has no mapping and some
    /// does; a record with no mapping at all is kept raw anyway.
    fn mark_lossy(&mut self) {
        if self
            .entries
            .iter()
            .any(|entry| !matches!(entry, SessionEntryType::Unknown { .. }))
        {
            self.raw_reason.get_or_insert(RawRecordReason::PartiallyMapped);
        }
    }
}

/// Per-conversion state of the shared parsers that read a session's
/// records in order (Codex's held session header, AntiGravity's call
/// pairing, Goose's header line), created on first use.
struct RecordContext<'a> {
    path: &'a Path,
    records_seen: u64,
    codex: Option<CodexSessionEventParser>,
    agy: Option<AntiGravitySessionWatcher>,
    gemini: Option<GeminiRecordReader>,
    grok: Option<GrokSessionWatcher>,
    goose: Option<GooseSessionWatcher>,
}

impl<'a> RecordContext<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            records_seen: 0,
            codex: None,
            agy: None,
            gemini: None,
            grok: None,
            goose: None,
        }
    }
}

/// Qwen Code record types (`ah_agents::session_watchers::qwen`); `system`
/// maps to no event.
const QWEN_RECORD_TYPES: &[&str] = &["user", "assistant", "tool_result", "system"];

/// Project one record: its own timestamp, and what it converts to.
fn project_record(
    context: &mut RecordContext<'_>,
    format: RecordFormat,
    record_offset: u64,
    text: &str,
) -> (Option<DateTime<Utc>>, RecordProjection) {
    let first_record = context.records_seen == 0;
    context.records_seen += 1;
    let mut projection = RecordProjection::new(record_offset, text);
    let value = match serde_json::from_str::<Value>(text) {
        Ok(value) => value,
        Err(_) => {
            projection.raw_reason = Some(RawRecordReason::NotJson);
            return (None, projection);
        }
    };
    projection.record_type = non_empty_str(value.get("type"));
    let own_timestamp = || parse_timestamp(value.get("timestamp"));
    let timestamp = match format {
        RecordFormat::ClaudeCode { sub_agent } => {
            project_claude_line(&value, sub_agent, &mut projection);
            own_timestamp().or_else(|| parse_timestamp(value.pointer("/snapshot/timestamp")))
        }
        RecordFormat::Codex => {
            let parser =
                context.codex.get_or_insert_with(|| CodexSessionEventParser::new(record_offset));
            project_codex_line(parser, &value, text, &mut projection);
            own_timestamp()
        }
        RecordFormat::AntiGravity => {
            let watcher = context
                .agy
                .get_or_insert_with(|| AntiGravitySessionWatcher::new(context.path.to_path_buf()));
            match watcher.convert_line(record_offset, text) {
                Ok(events) => projection.take_events(events),
                Err(_) => projection.raw_reason = Some(RawRecordReason::NotUnderstood),
            }
            parse_timestamp(value.get("created_at"))
        }
        RecordFormat::Gemini => {
            // One reader per conversion: a message Gemini CLI appends again
            // converts only what is new in it.
            let reader = context.gemini.get_or_insert_with(GeminiRecordReader::default);
            match reader.read_line(text) {
                GeminiRecord::Entries(entries) => projection.take_entries(entries),
                // A record that converts to nothing by design (a metadata
                // update, a rewind, a notice).
                GeminiRecord::NoEvent(reason) => {
                    projection.understood = true;
                    // A `user` or `gemini` message with no text and no call
                    // (a prompt of an image only) is input the conversion
                    // lost, never part of an empty session
                    // (Native-Session-Migration.md R2).
                    projection.unconverted_input = reason == GeminiNoEventReason::EmptyMessage;
                }
                GeminiRecord::Carried(..) => projection.understood = true,
            }
            if let Some(model) = non_empty_str(value.get("model")) {
                projection.fields.model = Some(model);
            }
            // The watcher maps a message's text and calls, not its
            // `thoughts`.
            if value
                .get("thoughts")
                .and_then(Value::as_array)
                .is_some_and(|thoughts| !thoughts.is_empty())
            {
                projection.mark_lossy();
            }
            own_timestamp().or_else(|| parse_timestamp(value.get("startTime")))
        }
        RecordFormat::Qwen => {
            projection.take_entries(QwenSessionWatcher::parse_line(text, first_record));
            projection.understood = projection
                .record_type
                .as_deref()
                .is_some_and(|kind| QWEN_RECORD_TYPES.contains(&kind));
            let fields = &mut projection.fields;
            fields.native_session_id = non_empty_str(value.get("sessionId"));
            fields.cwd = non_empty_str(value.get("cwd"));
            fields.agent_version = non_empty_str(value.get("version"));
            fields.git_branch = non_empty_str(value.get("gitBranch"));
            fields.model = non_empty_str(value.get("model"));
            own_timestamp()
        }
        RecordFormat::Copilot => {
            match CopilotSessionWatcher::parse_line(text, record_offset) {
                // The parser projects six record types and returns nothing
                // for every other one, known or not, so a record it projects
                // to nothing is one the converter does not understand.
                Ok(events) if events.is_empty() => projection.understood = false,
                Ok(events) => projection.take_events(events),
                Err(_) => projection.raw_reason = Some(RawRecordReason::NotUnderstood),
            }
            own_timestamp()
        }
        RecordFormat::Grok => {
            let watcher = context
                .grok
                .get_or_insert_with(|| GrokSessionWatcher::new(context.path.to_path_buf()));
            match watcher.parse_entry(record_offset, text) {
                Ok(events) => projection.take_events(events),
                Err(_) => projection.raw_reason = Some(RawRecordReason::NotUnderstood),
            }
            projection.fields.model = non_empty_str(value.get("model_id"));
            own_timestamp()
        }
        RecordFormat::GooseJsonl => {
            let watcher = context
                .goose
                .get_or_insert_with(|| GooseSessionWatcher::new(context.path.to_path_buf()));
            match watcher.parse_entry(record_offset, text, first_record) {
                Ok(events) => projection.take_events(events),
                Err(_) => projection.raw_reason = Some(RawRecordReason::NotUnderstood),
            }
            // The reader converts a message block by block, as a row's;
            // a block it projects to nothing is kept with the line.
            let role = value.get("role").and_then(Value::as_str).unwrap_or("assistant");
            let blocks = value.get("content").and_then(Value::as_array);
            let (lossy, unknown) =
                goose_dropped_blocks(role, blocks.map_or(&[][..], Vec::as_slice));
            if unknown {
                projection.understood = false;
            }
            if lossy {
                projection.mark_lossy();
            }
            // `created`: Unix seconds (`docs/research/Goose-Session-File-Format.md`).
            unix_seconds(value.get("created"))
        }
        RecordFormat::GooseStore => project_goose_store_record(&value, &mut projection),
        RecordFormat::OpenCodeStore => project_opencode_record(&value, &mut projection),
    };
    (timestamp, projection)
}

/// Whether a Goose message's `blocks` hold one the reader projects to
/// nothing (`lossy`), and whether such a block is of a type the projection
/// does not model (`unknown`), rather than one that maps to nothing by
/// design (goose's own `<turn-context>` row).
fn goose_dropped_blocks(role: &str, blocks: &[Value]) -> (bool, bool) {
    let (mut lossy, mut unknown) = (false, false);
    for block in blocks {
        if GooseSessionWatcher::project_sqlite_block(block, role).is_none() {
            lossy = true;
            unknown |= !matches!(
                block.get("type").and_then(Value::as_str),
                Some(
                    "text"
                        | "toolRequest"
                        | "toolResponse"
                        | "thinking"
                        | "reasoning"
                        | "systemNotification"
                )
            );
        }
    }
    (lossy, unknown)
}

/// Project a Goose `sessions.db` record ([`store_records`]): the session row
/// states the session's fields, and a message row maps block by block.
fn project_goose_store_record(
    value: &Value,
    projection: &mut RecordProjection,
) -> Option<DateTime<Utc>> {
    let row = &value["row"];
    match projection.record_type.as_deref() {
        Some(store_records::GOOSE_SESSION_RECORD) => {
            projection.understood = true;
            projection.fields.native_session_id = non_empty_str(row.get("id"));
            projection.fields.cwd = non_empty_str(row.get("working_dir"));
            parse_timestamp(row.get("created_at"))
        }
        Some(store_records::GOOSE_MESSAGE_RECORD) => {
            let role = row.get("role").and_then(Value::as_str).unwrap_or("assistant");
            let blocks = row
                .get("content_json")
                .and_then(Value::as_str)
                .and_then(|content| serde_json::from_str::<Vec<Value>>(content).ok());
            match blocks {
                Some(blocks) => {
                    let entries: Vec<SessionEntryType> = blocks
                        .iter()
                        .filter_map(|block| GooseSessionWatcher::project_sqlite_block(block, role))
                        .collect();
                    let (dropped, unknown) = goose_dropped_blocks(role, &blocks);
                    let lossy = dropped
                        || entries
                            .iter()
                            .any(|entry| matches!(entry, SessionEntryType::Unknown { .. }));
                    projection.take_entries(entries);
                    if unknown {
                        projection.understood = false;
                    }
                    if lossy {
                        projection.mark_lossy();
                    }
                }
                None => projection.raw_reason = Some(RawRecordReason::NotUnderstood),
            }
            // `created_timestamp`: Unix seconds, as Goose writes it.
            unix_seconds(row.get("created_timestamp"))
        }
        _ => None,
    }
}

/// Project an OpenCode record ([`store_records`]): the session states the
/// session's fields, a message its model and cwd, and a part maps through
/// [`OpenCodeSessionWatcher::project_part`]. Times are Unix milliseconds.
fn project_opencode_record(
    value: &Value,
    projection: &mut RecordProjection,
) -> Option<DateTime<Utc>> {
    let row = &value["row"];
    // A message or part document (the `data` column, or a storage file),
    // and a storage session file's document.
    let data = row.get("data").and_then(Value::as_str).map(serde_json::from_str::<Value>);
    let data = match data {
        Some(Ok(data)) => Some(data),
        Some(Err(_)) => {
            projection.raw_reason = Some(RawRecordReason::NotUnderstood);
            return unix_millis(row.get("time_created"));
        }
        None => None,
    };
    let field = |key: &str| {
        row.get(key)
            .filter(|value| !value.is_null())
            .or_else(|| data.as_ref()?.get(key))
    };
    match projection.record_type.as_deref() {
        Some(store_records::OPENCODE_SESSION_RECORD) => {
            projection.understood = true;
            let fields = &mut projection.fields;
            fields.native_session_id = non_empty_str(field("id"));
            fields.cwd = non_empty_str(field("directory"));
            fields.agent_version = non_empty_str(field("version"));
            // A sub-agent's session names the session that spawned it.
            fields.parent_native_session_id =
                non_empty_str(field("parent_id")).or_else(|| non_empty_str(field("parentID")));
            if fields.parent_native_session_id.is_some() {
                fields.parent_relation = Some(ParentRelation::SubAgent);
            }
            unix_millis(row.get("time_created"))
                .or_else(|| unix_millis(data.as_ref()?.pointer("/time/created")))
        }
        Some(store_records::OPENCODE_MESSAGE_RECORD) => {
            projection.understood = true;
            let data = data.as_ref()?;
            projection.fields.model = non_empty_str(data.get("modelID"))
                .or_else(|| non_empty_str(data.pointer("/model/modelID")));
            projection.fields.cwd = non_empty_str(data.pointer("/path/cwd"));
            unix_millis(data.pointer("/time/created"))
                .or_else(|| unix_millis(row.get("time_created")))
        }
        Some(store_records::OPENCODE_PART_RECORD) => {
            let Some(data) = data.as_ref() else {
                projection.raw_reason = Some(RawRecordReason::NotUnderstood);
                return unix_millis(row.get("time_created"));
            };
            let role = value.get("role").and_then(Value::as_str).unwrap_or("assistant");
            projection.take_entries(OpenCodeSessionWatcher::project_part(role, data));
            unix_millis(data.pointer("/time/start"))
                .or_else(|| unix_millis(data.pointer("/state/time/start")))
                .or_else(|| unix_millis(row.get("time_created")))
        }
        _ => None,
    }
}

/// Project a Claude Code transcript line (`docs/research/Claude-Session-File-Format.md`).
///
/// Every content block is mapped: text, thinking, `tool_use` and
/// `tool_result`, in block order. A record with a block of another kind (an
/// image, say) keeps its mapped blocks and is also carried raw. Claude
/// Code's own non-conversational record types ([`is_claude_record_type`])
/// are understood and carried raw; any other type is not understood.
fn project_claude_line(value: &Value, sub_agent: bool, projection: &mut RecordProjection) {
    let session_id = non_empty_str(value.get("sessionId"));
    // A sub-agent transcript's records carry the PARENT's session ID; the
    // sub-agent's own ID is the path rule's.
    if sub_agent {
        projection.fields.parent_native_session_id = session_id;
        if projection.fields.parent_native_session_id.is_some() {
            projection.fields.parent_relation = Some(ParentRelation::SubAgent);
        }
    } else {
        projection.fields.native_session_id = session_id;
    }
    projection.fields.cwd = non_empty_str(value.get("cwd"));
    projection.fields.git_branch = non_empty_str(value.get("gitBranch"));
    projection.fields.agent_version = non_empty_str(value.get("version"));
    // Claude Code stamps messages it synthesizes itself `<synthetic>`; that
    // is not the session's model.
    projection.fields.model =
        non_empty_str(value.pointer("/message/model")).filter(|model| !model.starts_with('<'));

    let record_type = projection.record_type.clone().unwrap_or_default();
    let assistant = match record_type.as_str() {
        "user" => false,
        "assistant" => true,
        other => {
            projection.understood = is_claude_record_type(other);
            claude_session_metadata(other, value, sub_agent, projection);
            return;
        }
    };
    projection.understood = true;
    let mut lossy = false;
    match value.pointer("/message/content") {
        Some(Value::String(text)) => projection.entries.push(claude_text(assistant, text, false)),
        Some(Value::Array(blocks)) => {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => match block.get("text").and_then(Value::as_str) {
                        Some(text) => projection.entries.push(claude_text(assistant, text, false)),
                        None => lossy = true,
                    },
                    Some("thinking") if assistant => {
                        match block.get("thinking").and_then(Value::as_str) {
                            Some(text) => {
                                projection.entries.push(claude_text(assistant, text, true));
                            }
                            None => lossy = true,
                        }
                    }
                    Some("tool_use") if assistant => {
                        projection.entries.push(SessionEntryType::ToolUse {
                            tool_name: non_empty_str(block.get("name"))
                                .unwrap_or_else(|| UNKNOWN_TOOL_NAME.to_string()),
                            tool_id: non_empty_str(block.get("id")),
                            args: block.get("input").cloned().unwrap_or(Value::Null),
                        })
                    }
                    Some("tool_result") if !assistant => {
                        let (content, complete) = claude_tool_result_text(block.get("content"));
                        lossy |= !complete;
                        projection.entries.push(SessionEntryType::ToolResult {
                            tool_id: non_empty_str(block.get("tool_use_id")).unwrap_or_default(),
                            content,
                            is_error: block
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        });
                    }
                    _ => lossy = true,
                }
            }
        }
        _ => lossy = true,
    }
    if lossy {
        projection.raw_reason = Some(RawRecordReason::PartiallyMapped);
    }
}

/// The session fields Claude Code's own metadata records state
/// (`docs/research/Claude-Session-File-Format.md`, "Records not converted by
/// design"); the record itself is still carried raw.
///
/// - `pr-link` links a pull request (`prUrl`, `prNumber`, `prRepository`);
///   most linked URLs appear nowhere else in the transcript, so they go in
///   the session information, where the index reads session metadata. One
///   without a URL links nothing.
/// - `fork-context-ref` names the session a forked transcript was forked
///   from (`parentSessionId`). A sub-agent transcript's parent is its
///   directory's session, so the reference does not replace it there.
fn claude_session_metadata(
    record_type: &str,
    value: &Value,
    sub_agent: bool,
    projection: &mut RecordProjection,
) {
    match record_type {
        "pr-link" => {
            if let Some(url) = non_empty_str(value.get("prUrl")) {
                projection.fields.pull_request = Some(LinkedPullRequest {
                    url,
                    number: value.get("prNumber").and_then(Value::as_u64),
                    repository: non_empty_str(value.get("prRepository")),
                });
            }
        }
        "fork-context-ref" if !sub_agent => {
            if let Some(parent) = non_empty_str(value.get("parentSessionId")) {
                projection.fields.parent_native_session_id = Some(parent);
                projection.fields.parent_relation = Some(ParentRelation::Fork);
            }
        }
        _ => {}
    }
}

fn claude_text(assistant: bool, text: &str, is_thinking: bool) -> SessionEntryType {
    if assistant {
        SessionEntryType::AgentMessage {
            content: text.to_string(),
            is_thinking,
        }
    } else {
        SessionEntryType::UserMessage {
            content: text.to_string(),
        }
    }
}

/// The text of a Claude `tool_result` block's `content` (a string, or an
/// array of text blocks), and whether every part of it was text.
fn claude_tool_result_text(content: Option<&Value>) -> (String, bool) {
    match content {
        None | Some(Value::Null) => (String::new(), true),
        Some(Value::String(text)) => (text.clone(), true),
        Some(Value::Array(parts)) => {
            let mut complete = true;
            let mut texts = Vec::new();
            for part in parts {
                match (part.get("type").and_then(Value::as_str), part.get("text")) {
                    (Some("text"), Some(Value::String(text))) => texts.push(text.as_str()),
                    _ => complete = false,
                }
            }
            (texts.join("\n"), complete)
        }
        Some(other) => (other.to_string(), false),
    }
}

/// Project a Codex rollout line (`docs/research/Codex-Session-File-Format.md`)
/// through the shared Codex parser, one per conversion so its held-header
/// rule applies, and read the session fields its `session_meta` and
/// `turn_context` records state.
fn project_codex_line(
    parser: &mut CodexSessionEventParser,
    value: &Value,
    text: &str,
    projection: &mut RecordProjection,
) {
    let mut line = text.as_bytes().to_vec();
    line.push(b'\n');
    let mut events = Vec::new();
    let mut rejected = false;
    for parsed in parser.parse_new_content(&line) {
        match parsed {
            Ok(parsed) => events.extend(parsed),
            Err(_) => rejected = true,
        }
    }
    projection.take_events(events);
    if rejected {
        projection.raw_reason = Some(RawRecordReason::NotUnderstood);
    } else if !projection.understood {
        // Only a record handed on as `Unknown` is asked, so a conversion
        // projects each of the others once.
        projection.carried_by_design = CodexSessionWatcher::carried_reason(value).is_some();
    }
    // Counted only when the record maps to no event (`push_record`). Asked
    // of every record, as a header the parser held may have been released
    // onto this one: the check is a few field reads.
    projection.unconverted_input = CodexSessionWatcher::carries_user_input(value);
    // A pre-0.32 rollout's untyped first line (`SessionMetaWithGit`) names the
    // repository in `git.repository_url`; the shared parser holds its header
    // until a later line supplies the working directory, so it is read here,
    // from the record that states it.
    if value.get("type").is_none()
        && value.get("record_type").is_none()
        && value.get("payload").is_none()
    {
        if let Some(repository) = non_empty_str(value.pointer("/git/repository_url")) {
            projection.repository = Some(repository);
        }
    }
    let payload = value.get("payload");
    // The shared parser reads a tool output only when it is a string; an
    // output object (older rollouts write `{"content": …}`) would map to an
    // empty result, so the record is kept whole as well.
    let output = payload.filter(|payload| {
        matches!(
            payload.get("type").and_then(Value::as_str),
            Some("function_call_output" | "custom_tool_call_output")
        )
    });
    if output
        .and_then(|payload| payload.get("output"))
        .is_some_and(|output| !output.is_string())
    {
        projection.raw_reason = Some(RawRecordReason::PartiallyMapped);
    }
    match projection.record_type.as_deref() {
        Some("session_meta") => {
            let Some(payload) = payload else { return };
            // Current Codex flattens `SessionMeta` into the payload; older
            // writers nested it under `payload.meta`.
            let meta = payload.get("meta").unwrap_or(payload);
            let fields = &mut projection.fields;
            fields.native_session_id = non_empty_str(meta.get("id"));
            fields.cwd = non_empty_str(meta.get("cwd"));
            fields.agent_version = non_empty_str(meta.get("cli_version"));
            fields.git_branch = non_empty_str(payload.pointer("/git/branch"))
                .or_else(|| non_empty_str(meta.pointer("/git/branch")));
            projection.repository = non_empty_str(payload.pointer("/git/repository_url"))
                .or_else(|| non_empty_str(meta.pointer("/git/repository_url")));
            fields.model = non_empty_str(meta.get("model"));
            let spawned_by = non_empty_str(meta.get("parent_thread_id")).or_else(|| {
                non_empty_str(meta.pointer("/source/subagent/thread_spawn/parent_thread_id"))
            });
            if let Some(parent) = spawned_by {
                fields.parent_native_session_id = Some(parent);
                fields.parent_relation = Some(ParentRelation::SubAgent);
            } else if let Some(parent) = non_empty_str(meta.get("forked_from_id")) {
                fields.parent_native_session_id = Some(parent);
                fields.parent_relation = Some(ParentRelation::Fork);
            }
        }
        Some("turn_context") => {
            let Some(payload) = payload else { return };
            projection.fields.model = non_empty_str(payload.get("model"));
            projection.fields.cwd = non_empty_str(payload.get("cwd"));
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Reader-event conversion (the read-only sources)
// ---------------------------------------------------------------------------

/// The keys a reader-handed record's own timestamp is looked up under.
const READER_TIMESTAMP_KEYS: &[&str] = &["timestamp", "created_at", "createdAt", "time"];

/// Convert a session from the events its reader handed on
/// ([`ConversionMode::Watcher`]). The events of one native record share its
/// offset and raw record, and are converted together, so a record's events
/// and its raw copy stay together; an `Unknown` event (a record the reader
/// does not convert) is carried raw.
fn convert_watcher_read(session: &NativeSessionRead, origin_host: String) -> ConvertedSession {
    let mut known = SessionFields {
        native_session_id: session.identity.metadata_session_id.clone(),
        model: session.timeline.session.model.clone(),
        ..SessionFields::default()
    };
    if let [cwd] = session.identity.metadata_cwds.as_slice() {
        known.cwd = Some(cwd.to_string_lossy().into_owned());
    }
    let header = ImportHeader {
        agent: session.source_agent,
        native_path: session.path.clone(),
        origin_host,
        path_session_id: session.identity.path_session_id.clone(),
        known,
        start_timestamp: None,
    };
    let mut builder = FrameBuilder::new(&header);
    builder.stats.covered_bytes =
        std::fs::metadata(&session.path).map(|metadata| metadata.len()).unwrap_or(0);
    let mut events = session.events.iter().peekable();
    while let Some(first) = events.next() {
        let mut group = vec![first];
        while let Some(next) = events.peek() {
            if next.file_offset != first.file_offset || next.raw_json != first.raw_json {
                break;
            }
            group.push(next);
            events.next();
        }
        let (timestamp, projection) = project_reader_record(&group);
        builder.push_record(timestamp, projection);
    }
    let mut converted = builder.finish(&header, ConversionMode::Watcher, false);
    converted.warnings.extend(session.identity.warnings.clone());
    let mut covered = Vec::new();
    for frame in &converted.frames {
        covered.extend_from_slice(&frame.payload);
        covered.push(b'\n');
    }
    converted.covered = CoveredBytes(covered);
    // The reader's own R2 test: every record it handed on is one the agent
    // writes (a Muse session that never ran a turn holds only its header).
    converted.recognized_records_only =
        holds_recognized_records(&session.source_agent.to_agent_type(), &session.events);
    converted
}

/// What one record a reader handed on converts to: its events, its raw
/// record (or, when the reader kept none, what its `Unknown` events say),
/// and its own timestamp when the raw record names one.
fn project_reader_record(group: &[&SessionFileEvent]) -> (Option<DateTime<Utc>>, RecordProjection) {
    let raw = group.iter().find_map(|event| event.raw_json.as_deref());
    let offset = group.first().map_or(0, |event| event.file_offset);
    let mut projection = RecordProjection::new(offset, raw.unwrap_or_default());
    let value = raw.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    projection.record_type = value.as_ref().and_then(|value| non_empty_str(value.get("type")));
    let timestamp = value.as_ref().and_then(|value| {
        READER_TIMESTAMP_KEYS.iter().find_map(|key| parse_timestamp(value.get(*key)))
    });
    if raw.is_none() {
        projection.raw_text = group
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::Unknown { description } => Some(description.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    projection.take_entries(group.iter().map(|event| event.entry_type.clone()).collect());
    (timestamp, projection)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> ImportHeader {
        ImportHeader {
            agent: SessionFileAgent::ClaudeCode,
            native_path: PathBuf::from("/synthetic/session.jsonl"),
            origin_host: "synthetic-host".into(),
            path_session_id: Some("path-id".into()),
            known: SessionFields::default(),
            start_timestamp: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_trailing_partial_line_is_not_covered() {
        let bytes = b"{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n{\"type\":\"us";
        let converted = convert_lines(
            &header(),
            RecordFormat::ClaudeCode { sub_agent: false },
            bytes,
        );
        assert_eq!(converted.stats.native_records, 1);
        assert_eq!(converted.stats.uncovered_tail_bytes, 11);
        assert_eq!(converted.frames.first().map(|frame| frame.seq), Some(1));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_line_that_is_not_json_is_carried_raw() {
        let bytes = b"not json at all\n";
        let converted = convert_lines(
            &header(),
            RecordFormat::ClaudeCode { sub_agent: false },
            bytes,
        );
        assert_eq!(converted.stats.unparseable_records, 1);
        assert_eq!(converted.stats.raw_records, 1);
        // Frame 1 is the session information and frame 2 the account
        // handoff (FM2 Spec Changes record 24); the raw record follows.
        let raw: Value = serde_json::from_slice(&converted.frames[2].payload).expect("JSON");
        assert_eq!(raw["message"], "not json at all");
        assert_eq!(raw[IMPORT_EXTENSION_FIELD]["reason"], "not_json");
    }

    /// The account handoff frame 2 of a conversion carries, if any.
    fn frame_two_handoff(
        converted: &ConvertedSession,
    ) -> Option<ah_rest_api_contract::SwitchOsAccountHandoff> {
        let frame = converted.frames.get(1)?;
        assert_eq!(frame.seq, 2);
        serde_json::from_slice::<SessionEvent>(&frame.payload).ok()?.account_handoff()
    }

    /// FM2 Spec Changes record 24 (`specs/Fleet-Session-Archive.md` § 3,
    /// "The frames of an imported session"): frame 2 is the session's
    /// account handoff, that of a session with no account (no associated
    /// account, no allow-list, an empty exposure set) with the import's
    /// workspace facts: a Claude Code transcript names no repository for its
    /// working directory, and the view is the whole workspace. It is written
    /// with the first record (its timestamp is frame 1's), so the conversion
    /// stays prefix-stable, and converting the same bytes twice gives the
    /// same frames.
    #[test]
    #[serial_test::parallel(env)]
    fn frame_two_is_the_account_less_handoff_with_the_imports_workspace_facts() {
        let bytes = b"{\"type\":\"user\",\"cwd\":\"/work\",\"sessionId\":\"s-1\",\"timestamp\":\"2026-01-02T03:04:05.000Z\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n{\"type\":\"user\",\"timestamp\":\"2026-01-02T03:04:06.000Z\",\"message\":{\"role\":\"user\",\"content\":\"again\"}}\n";
        let format = RecordFormat::ClaudeCode { sub_agent: false };
        let converted = convert_lines(&header(), format, bytes);
        let handoff = frame_two_handoff(&converted).expect("frame 2 is the account handoff");
        assert_eq!(
            handoff,
            ah_rest_api_contract::SwitchOsAccountHandoff {
                workspace_facts: Some(ah_domain_types::WorkspaceFacts::default()),
                ..ah_rest_api_contract::SwitchOsAccountHandoff::default()
            }
        );
        assert_eq!(
            converted.frames[1].timestamp_ns,
            converted.frames[0].timestamp_ns
        );
        assert_eq!(
            converted.frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            (1..=u32::try_from(converted.frames.len()).expect("few")).collect::<Vec<_>>()
        );
        let handoffs = converted
            .frames
            .iter()
            .filter(|frame| {
                serde_json::from_slice::<SessionEvent>(&frame.payload)
                    .is_ok_and(|event| event.account_handoff().is_some())
            })
            .count();
        assert_eq!(handoffs, 1, "one handoff, however many records");

        assert_eq!(
            convert_lines(&header(), format, bytes).frames,
            converted.frames,
            "deterministic"
        );
        let first_line = &bytes[..=bytes.iter().position(|b| *b == b'\n').expect("a line")];
        let prefix = convert_lines(&header(), format, first_line);
        assert_eq!(
            prefix.frames[..],
            converted.frames[..prefix.frames.len()],
            "prefix-stable"
        );
    }

    /// Record 24: the handoff names the repository the native file names for
    /// the session's working directory. A Codex rollout's `session_meta`
    /// names it (`git.repository_url`); the import records it without URL
    /// credentials (repository identity, never a clone source), and an older
    /// rollout's untyped header names it the same way.
    #[test]
    #[serial_test::parallel(env)]
    fn the_handoff_names_the_repository_a_codex_rollout_names() {
        let codex_header = ImportHeader {
            agent: SessionFileAgent::Codex,
            native_path: PathBuf::from("/synthetic/rollout.jsonl"),
            origin_host: "synthetic-host".into(),
            path_session_id: None,
            known: SessionFields::default(),
            start_timestamp: None,
        };
        let meta = json!({
            "timestamp": "2026-01-02T03:04:05.000Z",
            "type": "session_meta",
            "payload": {
                "id": "0199f1c2-0000-7000-8000-000000000001",
                "timestamp": "2026-01-02T03:04:05.000Z",
                "cwd": "/work/app",
                "cli_version": "0.162.1",
                "git": {
                    "commit_hash": "abc",
                    "branch": "main",
                    "repository_url": "https://user:secret@example.invalid/org/app.git"
                }
            }
        });
        let bytes = format!("{meta}\n");
        let converted = convert_lines(&codex_header, RecordFormat::Codex, bytes.as_bytes());
        let handoff = frame_two_handoff(&converted).expect("frame 2 is the account handoff");
        assert_eq!(
            handoff.workspace_facts,
            Some(ah_domain_types::WorkspaceFacts {
                repositories: vec!["https://example.invalid/org/app.git".to_string()],
                view_is_subset: false,
            })
        );
        assert_eq!(handoff.associated_account, None);
        assert!(handoff.history_exposed_repositories.is_empty());

        let legacy = json!({
            "id": "0b0e2f8e-1111-4111-8111-00000000c0de",
            "timestamp": "2025-07-01T10:00:00.000Z",
            "instructions": null,
            "git": {"commit_hash": "abc", "branch": "main",
                    "repository_url": "git@example.invalid:org/app.git"}
        });
        let bytes = format!("{legacy}\n");
        let converted = convert_lines(&codex_header, RecordFormat::Codex, bytes.as_bytes());
        assert_eq!(
            frame_two_handoff(&converted).and_then(|handoff| handoff.workspace_facts),
            Some(ah_domain_types::WorkspaceFacts {
                repositories: vec!["git@example.invalid:org/app.git".to_string()],
                view_is_subset: false,
            })
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_field_changes_are_reported_once() {
        let mut current = SessionFields::default();
        let observed = SessionFields {
            git_branch: Some("main".into()),
            ..SessionFields::default()
        };
        assert_eq!(
            current.take_changes(&observed).git_branch.as_deref(),
            Some("main")
        );
        assert!(current.take_changes(&observed).is_empty());
    }
}

#[cfg(test)]
mod frame_bound_tests {
    //! The frame bound ([`MAX_FRAME_PAYLOAD_BYTES`],
    //! `specs/Fleet-Session-Archive.md` §3 "Upload format").
    use super::*;

    fn tool_result_payload(output: &str) -> Vec<u8> {
        let event = SessionEvent::tool_result(
            "Bash".to_string(),
            output.to_string(),
            "toolu_1".to_string(),
            SessionToolStatus::Completed,
            1_000,
        );
        session_event_payload(&event, None)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_oversized_payload_keeps_its_event_and_the_start_of_its_text() {
        let output = format!("BEGIN-{}-END", "é".repeat(5_000));
        let payload = tool_result_payload(&output);
        let limit = 4_096;
        let bounded = bound_payload_to(&payload, limit).expect("bounded");
        assert!(bounded.len() <= limit, "{} > {limit}", bounded.len());
        let event: SessionEvent = serde_json::from_slice(&bounded).expect("a SessionEvent");
        let SessionEvent::ToolResult(result) = event else {
            panic!("still the tool result");
        };
        let text = String::from_utf8(result.tool_output).expect("cut at a char boundary");
        assert!(text.starts_with("BEGIN-é"), "{text:.40}");
        assert!(text.ends_with(TRUNCATION_NOTE));
        assert_eq!(result.tool_execution_id, b"toolu_1");
        let raw: Value = serde_json::from_slice(&bounded).expect("JSON");
        let marker = &raw[IMPORT_EXTENSION_FIELD][TRUNCATED_FIELD];
        assert_eq!(marker["original_bytes"], payload.len());
        assert_eq!(marker["original_sha256"], sha256_hex(&payload));
        assert_eq!(
            marker["fields"].as_array().map(Vec::len),
            Some(1),
            "{marker}"
        );
        // A payload within the bound is not touched by the builder.
        assert!(bound_payload_to(&tool_result_payload("short"), limit).is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_payload_of_many_small_values_becomes_a_marked_raw_record() {
        let many: Vec<String> = (0..2_000).map(|n| format!("v{n:05}")).collect();
        let event = SessionEvent::tool_use(
            "Bash".to_string(),
            serde_json::to_string(&many).expect("json"),
            "toolu_2".to_string(),
            SessionToolStatus::Started,
            1_000,
        );
        let mut extension = Map::new();
        extension.insert("values".into(), json!(many));
        let payload = session_event_payload(&event, Some(extension));
        // 16 KiB, not 8 KiB: `oversized_payload_record` reserves 4096 bytes of
        // `limit / 2` for the record it wraps the kept text in, so at a limit of
        // 8192 it keeps `4096 - 4096 = 0` bytes and the message is the
        // truncation note alone. The prefix assertion at the end of this test
        // could never hold there -- the formula is sized for the real caller,
        // which passes `MAX_FRAME_PAYLOAD_BYTES` (32 MiB) and keeps 16 MiB. The
        // payload here is over 36 KiB, so it still cannot fit in 16 KiB.
        let limit = 16_384;
        // The tool's arguments are one long string: shortened. The extension's
        // many values are never touched, so the payload cannot fit.
        assert!(bound_payload_to(&payload, limit).is_none());
        let (fallback, bytes) = oversized_payload_record(&payload, None, limit);
        assert!(bytes.len() <= limit, "{} > {limit}", bytes.len());
        assert!(matches!(fallback, SessionEvent::Log(_)));
        let raw: Value = serde_json::from_slice(&bytes).expect("JSON");
        assert_eq!(raw[IMPORT_EXTENSION_FIELD]["record"], NATIVE_RECORD);
        assert_eq!(
            raw[IMPORT_EXTENSION_FIELD][TRUNCATED_FIELD]["original_bytes"],
            payload.len()
        );
        let message = raw["message"].as_str().expect("message");
        assert!(message.starts_with(&String::from_utf8_lossy(&payload[..64]).into_owned()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_record_over_the_frame_bound_converts_to_bounded_frames() {
        // A Claude Code tool result of 33 MiB: one native record whose frame
        // would exceed the bound.
        let output = format!("{}https://example.invalid/fsa6-tail", "y".repeat(33 << 20));
        let line = json!({
            "type": "user", "uuid": "u1", "sessionId": "s1", "cwd": "/home/dev/fsa6",
            "timestamp": "2026-10-02T08:00:00.000Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_9", "content": output}
            ]}
        })
        .to_string();
        let converted = convert_lines(
            &ImportHeader {
                agent: SessionFileAgent::ClaudeCode,
                native_path: PathBuf::from("/home/dev/.claude/projects/p/s1.jsonl"),
                origin_host: "fsa6-host".into(),
                path_session_id: Some("s1".into()),
                known: SessionFields::default(),
                start_timestamp: None,
            },
            RecordFormat::ClaudeCode { sub_agent: false },
            format!("{line}\n").as_bytes(),
        );
        assert!(
            converted
                .frames
                .iter()
                .all(|frame| frame.payload.len() <= MAX_FRAME_PAYLOAD_BYTES),
            "every frame is within the bound"
        );
        let cut: Vec<&ImportFrame> = converted
            .frames
            .iter()
            .filter(|frame| frame.payload.len() > MAX_FRAME_PAYLOAD_BYTES / 2)
            .collect();
        assert_eq!(cut.len(), 1, "the tool result alone was large");
        let event: SessionEvent = serde_json::from_slice(&cut[0].payload).expect("event");
        assert!(matches!(event, SessionEvent::ToolResult(_)), "{event:?}");
        assert_eq!(cut[0].kind_tag, session_event_kind_tag(&event));
        assert_eq!(converted.warnings.len(), 1, "{:?}", converted.warnings);
    }
}
