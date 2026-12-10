// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local path-based inspection and conversion for native agent session files.
//!
//! Source references are resolved before anything is parsed
//! (`specs/Native-Session-Migration.md` R1): an AntiGravity conversation ID,
//! `conversations/<id>.db`, `brain/<id>/` or either transcript all resolve to
//! the complete `transcript_full.jsonl` ([`resolve_session_inputs`]). Inputs
//! are then sniffed (R2): a SQLite file or a file whose first non-empty line
//! is not a JSON object is refused before a JSONL parser runs, and a parse
//! that yields no events, or fails on more than half of the lines, is an
//! error. Per-line failures are counted and reported once.
//!
//! A converted session's identity comes from the source (R3, R4): the
//! session ID from `--session-id`, the source's native metadata or the
//! per-agent path rule, never a generic file stem; the working directory from
//! `--cwd` or the source's native metadata, never the directory the command
//! runs in. The rules live in [`ah_agents::session_identity`] so that
//! `ah session migrate` applies the same ones. Every conversion reports its
//! fidelity (R8): event counts, lossy input, where the ID and cwd came from,
//! and that tool names are the source agent's.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

use ah_agents::agy_session::live_state as agy_live_state;
use ah_agents::agy_session::source::{
    self as agy_source, AgyDataRoots, AgyResolveOptions, AgySourceError, LossyFallback,
};
use ah_agents::agy_session::trajectory::AgyStoreKind;
use ah_agents::claude_code::installed_version as claude_installed_version;
use ah_agents::codex_session::installed_version as codex_installed_version;
use ah_agents::copilot_chat_session::CopilotChatSourceKind;
use ah_agents::cursor_session::CursorSourceKind;
use ah_agents::session_identity::{
    self, CwdSource, FidelityReport, IdentityOverrides, LiveStateItem, ResolvedIdentity,
    SessionIdSource, SourceIdentity, TargetIdentityRules,
};
use ah_agents::session_live_state;
use ah_agents::session_watchers::{
    AntiGravitySessionWatcher, ClaudeCodeSessionWatcher, CodexSessionWatcher,
    CopilotChatSessionWatcher, CopilotSessionWatcher, CursorSessionWatcher, GeminiSessionWatcher,
    GooseSessionWatcher, GrokSessionWatcher, MuseSessionWatcher, OpenCodeSessionIndex,
    OpenCodeSessionWatcher, QwenSessionWatcher, SessionEntryType, SessionFileEvent,
    SessionFileWatcher, ZedSessionWatcher, create_watcher_for_path, holds_recognized_records,
    infer_agent_type_from_path, jsonl_record_text, non_session_store_file,
    opencode_index::json_session_storage_dir, read_complete_session_file,
};
use ah_agents::zed_session::ZedStoreFile;
use ah_agents::{
    AntiGravitySessionWriter, ClaudeCodeSessionWriter, CodexSessionWriter, GeminiSessionWriter,
    GooseSessionWriter, GrokSessionWriter, OpenCodeSessionWriter, QwenSessionWriter,
};
use ah_core::{
    AgentSessionWriter, AgentType, FileModificationType, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SessionFileContent, SessionMetadata, ToolResult,
};
use ah_recorder::{AhrEvent, AhrReader, Record};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionToolStatus, WorkspaceStatus};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

use crate::rest_cli::{print_json, write_stderr_line, write_stdout, write_stdout_line};
use crate::session_import::{
    ConversionMode, ConvertedSession, IMPORT_EXTENSION_FIELD, ImportOptions, ImportProvenance,
    ImportStats, NATIVE_RECORD, SESSION_INFO_RECORD, convert_native_session, local_host_name,
    sub_agent_transcripts, write_frames_to_ahr,
};

const MAX_DISCOVERY_FILES: usize = 20_000;

#[derive(Debug, Args)]
pub struct SessionFileArgs {
    #[command(subcommand)]
    pub command: SessionFileCommands,
}

#[derive(Debug, Subcommand)]
pub enum SessionFileCommands {
    /// List native agent session files under a path.
    List(SessionFileListArgs),
    /// Inspect one native agent session file.
    Inspect(SessionFileInspectArgs),
    /// Convert native session files between supported agent formats.
    ///
    /// A file-to-file primitive: the result is written to --output, not
    /// installed where the target agent looks for sessions. To install a
    /// session so that the target agent can resume it, use
    /// `ah session migrate <source> --to <agent>`, which places it in the
    /// agent's store (Claude Code: $CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl)
    /// and prints the resume command.
    Convert(SessionFileConvertArgs),
    /// Inspect an Agent Harbor AHR recording file.
    #[command(name = "inspect-ahr")]
    InspectAhr(SessionFileInspectAhrArgs),
    /// Dry-run the import of every native session on this machine: parse it,
    /// derive its provenance, convert it to AHR and extract its index text,
    /// and report aggregates and structural signatures only.
    ///
    /// Read-only. Reports, per agent and agent version, files, bytes, the
    /// failures of each phase (parse, panics caught per file, provenance,
    /// conversion, index text), records the converter does not know, and AHR
    /// event-count mismatches, plus the structural signature (record type,
    /// field path, agent version) of each failure class. Agent Harbor's own
    /// test sessions in the real stores are counted apart. It never prints
    /// session content, file names or working directories
    /// (specs/Fleet-Session-Archive.md §6).
    Audit(crate::session_file_audit::SessionFileAuditArgs),
    /// Run one goose or opencode session-writer operation that parses a
    /// foreign SQLite database, reading the request as JSON on standard input
    /// and printing the answer as JSON. The daemon runs this in a helper
    /// process so that it never opens such a database itself
    /// (`ah_agents::session_writer_helper`).
    #[command(name = "writer-helper", hide = true)]
    WriterHelper,
}

/// How a source reference is resolved; shared by `list`, `inspect`,
/// `convert` and `ah session migrate`.
#[derive(Debug, Clone, Default, Args)]
pub struct SessionSourceArgs {
    /// Also search this AntiGravity data root for a bare conversation ID, and
    /// follow symlinks into it during discovery (repeatable).
    /// ~/.gemini/antigravity, ~/.gemini/antigravity-cli and the --app_data_dir
    /// of every running agy are always searched.
    #[arg(long = "agy-data-dir", value_name = "DIR")]
    pub agy_data_dirs: Vec<PathBuf>,
    /// Refuse an AntiGravity conversation whose transcript_full.jsonl is
    /// missing, instead of falling back to the lossy transcript.jsonl.
    #[arg(long = "require-full")]
    pub require_full: bool,
}

impl SessionSourceArgs {
    fn agy_options(&self) -> AgyResolveOptions {
        AgyResolveOptions {
            require_full: self.require_full,
        }
    }
}

/// The identity a converted session is written with (R3, R4); shared by
/// `convert`, `ah session export` and `ah session migrate`.
#[derive(Debug, Clone, Default, Args)]
pub struct SessionIdentityArgs {
    /// Session ID for the converted session. Defaults to the source's own ID
    /// (its metadata, else its path, e.g. AntiGravity brain/<id>/); a target
    /// whose IDs have a fixed format (a UUID; opencode's `ses_…`) gets a fresh
    /// one when the source ID does not fit.
    #[arg(long = "session-id", value_name = "ID")]
    pub session_id: Option<String>,
    /// Working directory for the converted session. Defaults to the one the
    /// source records (AntiGravity: the conversation's workspace); the
    /// directory this command runs in is never used.
    #[arg(long = "cwd", value_name = "DIR")]
    pub cwd: Option<PathBuf>,
    /// Accept a working directory that does not exist.
    #[arg(long = "allow-missing-cwd")]
    pub allow_missing_cwd: bool,
}

impl SessionIdentityArgs {
    pub fn overrides(&self) -> IdentityOverrides {
        IdentityOverrides {
            session_id: self.session_id.clone(),
            cwd: self.cwd.clone(),
            allow_missing_cwd: self.allow_missing_cwd,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileListArgs {
    /// File or directory to inspect. Directories are searched recursively.
    /// An AntiGravity conversation ID, conversations/<id>.db or brain/<id>/
    /// lists the transcript it resolves to.
    pub path: PathBuf,
    /// Restrict discovery to one native agent format.
    #[arg(long = "agent", value_enum)]
    pub agent: Option<SessionFileAgent>,
    #[command(flatten)]
    pub source: SessionSourceArgs,
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileInspectArgs {
    /// Native agent session file to inspect. For AntiGravity this may also be
    /// a conversation ID, conversations/<id>.db or brain/<id>/.
    pub path: PathBuf,
    /// Source native agent format. Defaults to path-based detection.
    #[arg(long = "agent", value_enum)]
    pub agent: Option<SessionFileAgent>,
    /// Print parsed events instead of a summary.
    #[arg(long)]
    pub events: bool,
    #[command(flatten)]
    pub source: SessionSourceArgs,
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileConvertArgs {
    /// Source native agent session file, or a directory containing session
    /// files. For AntiGravity this may also be a conversation ID,
    /// conversations/<id>.db or brain/<id>/.
    pub input: PathBuf,
    /// Source native agent format. Defaults to path-based detection.
    #[arg(long = "from", value_enum)]
    pub from: Option<SessionFileAgent>,
    #[command(flatten)]
    pub source: SessionSourceArgs,
    /// Target native agent format.
    #[arg(long = "to", value_enum)]
    pub to: SessionFileAgent,
    /// Output file, or an existing directory (required for many inputs) in
    /// which each session is written as <session-id>.<ext>. For Claude Code
    /// and Qwen, which find a session by its file stem, a file must be named
    /// <session-id>.jsonl.
    #[arg(long)]
    pub output: PathBuf,
    #[command(flatten)]
    pub identity: SessionIdentityArgs,
    /// Include events before this zero-based boundary. Defaults to all events.
    #[arg(long = "up-to-event-index")]
    pub up_to_event_index: Option<usize>,
    /// Append this user message to the converted session file.
    #[arg(long = "message")]
    pub message: Option<String>,
    /// Agent version to stamp when the target format carries one. A Claude
    /// Code (Codex) target defaults to the installed `claude --version`
    /// (`codex --version`) of the first claude (codex) on PATH, and fails
    /// when that cannot be determined.
    #[arg(long = "target-version", value_name = "VERSION")]
    pub target_version: Option<String>,
    /// Replace existing output files.
    #[arg(long)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SessionFileInspectAhrArgs {
    /// AHR recording file to inspect.
    pub path: PathBuf,
    /// Print every decoded AHR event as JSONL.
    #[arg(long)]
    pub events: bool,
    /// Print every raw AHR record as metadata-only JSONL.
    #[arg(long = "raw-records", conflicts_with = "events")]
    pub raw_records: bool,
    /// Maximum number of events to print with --events.
    #[arg(long)]
    pub limit: Option<usize>,
    /// List the prevented-halt episodes the recorded session counted (time,
    /// leaf key and name, source event, dedup key), then the per-leaf totals
    /// (`specs/Prevented-Halts-Metric.md` § "The developer tool"). It runs the
    /// prevented-halts fold itself, so the totals equal what the session
    /// published.
    #[arg(
        long = "prevented-halts",
        conflicts_with_all = ["events", "raw_records", "limit"]
    )]
    pub prevented_halts: bool,
}

#[derive(
    Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum SessionFileAgent {
    ClaudeCode,
    Codex,
    Goose,
    Opencode,
    Grok,
    Gemini,
    Qwen,
    Copilot,
    AntiGravity,
    /// Cursor: the CLI's `store.db`, its agent transcripts, and the IDE's
    /// `state.vscdb` (read-only; `ah_agents::cursor_session`).
    Cursor,
    /// GitHub Copilot Chat in VS Code: `chatSessions/<id>.json[l]` of a
    /// window's workspace storage, or of the empty-window global storage
    /// (read-only; `ah_agents::copilot_chat_session`). Not the Copilot CLI
    /// (`copilot`), whose `session-state/<id>/events.jsonl` is another format.
    CopilotChat,
    /// Windsurf's Cascade conversations, `~/.codeium/windsurf/cascade/<id>.pb`
    /// (read-only; `ah_agents::windsurf_session`).
    Windsurf,
    /// Zed's agent threads (`threads/threads.db`, many threads, and the
    /// legacy LMDB `threads/threads-db.1.mdb/data.mdb`) and text threads
    /// (`conversations/*.zed.json`) (read-only; `ah_agents::zed_session`).
    Zed,
    /// Muse Code: `$XDG_DATA_HOME/muse/sessions/<YYYY>/<MM>/<DD>/<id>/session.jsonl`
    /// (read-only; `ah_agents::session_watchers::muse`). Agent Harbor writes
    /// no Muse log: a Muse conversation is continued or forked through its
    /// session host (MSP `session/fork`), not by editing the log.
    Muse,
    /// ZCode: `<data root>/.zcode/cli/db/db.sqlite`, one SQLite store for
    /// every session of a home, with OpenCode's message/part schema
    /// (read-only; `ah_agents::session_watchers::zcode`). Agent Harbor writes
    /// no ZCode store until the ZCode campaign's M10.
    Zcode,
    /// MiniMax Code: `<data-dir>/v2/sessions/<YYYY>/<MM>/<DD>/<time>-session_<b64>/messages.jsonl`
    /// (`ah_agents::session_watchers::minimax_code`; written by
    /// `ah_agents::minimax_code_session`).
    MinimaxCode,
}

/// A native session file found by directory discovery.
#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredSessionFile {
    pub path: PathBuf,
    pub agent: SessionFileAgent,
    /// AntiGravity only: the conversation has no `transcript_full.jsonl`, so
    /// `path` is the lossy `transcript.jsonl`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lossy_fallback: Option<LossyFallback>,
}

/// One input a source reference resolved to.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedSessionInput {
    /// The file to parse.
    pub path: PathBuf,
    /// The agent format, when the reference or discovery determined it.
    /// `None` leaves detection to the parser's path-based inference.
    pub agent: Option<SessionFileAgent>,
    /// Set when an AntiGravity input fell back to the lossy transcript.
    pub lossy_fallback: Option<LossyFallback>,
    /// AntiGravity only: the conversation database, the native metadata of
    /// R3 and R4.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_database: Option<PathBuf>,
}

impl From<DiscoveredSessionFile> for ResolvedSessionInput {
    fn from(file: DiscoveredSessionFile) -> Self {
        let agy_database = (file.agent == SessionFileAgent::AntiGravity)
            .then(|| agy_source::database_of_transcript(&file.path))
            .flatten();
        Self {
            path: file.path,
            agent: Some(file.agent),
            lossy_fallback: file.lossy_fallback,
            agy_database,
        }
    }
}

impl ResolvedSessionInput {
    /// Print the lossy-input warning (R1) when this input fell back.
    pub(crate) fn warn_if_lossy(&self) {
        if let Some(lossy) = &self.lossy_fallback {
            // Best effort: a warning that cannot be written must not fail
            // the command it accompanies.
            let _ = write_stderr_line(format!(
                "warning: {}",
                agy_source::lossy_warning(&lossy.missing_full, &self.path)
            ));
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct NativeSessionSummary {
    path: PathBuf,
    agent: SessionFileAgent,
    /// The source's own session ID (metadata, else path rule), if any.
    session_id: Option<String>,
    session_id_source: Option<SessionIdSource>,
    /// The working directory the source records, when it records exactly
    /// one. Never the directory the command runs in.
    cwd: Option<PathBuf>,
    cwd_source: Option<CwdSource>,
    /// Every working directory the source records (AntiGravity workspaces).
    recorded_cwds: Vec<PathBuf>,
    event_count: usize,
    parsed_event_count: usize,
    /// Non-empty lines that failed to parse (R2: counted, not logged per line).
    skipped_line_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    lossy_fallback: Option<LossyFallback>,
    entry_type_counts: BTreeMap<String, usize>,
    /// Still-active scheduled and background work (R7), without
    /// dispositions (there is no target). `null`: not checked.
    live_state: Option<Vec<LiveStateItem>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeSessionConvertResult {
    pub input: PathBuf,
    pub output: PathBuf,
    pub from: SessionFileAgent,
    pub to: SessionFileAgent,
    /// The converted session's ID (R3).
    pub session_id: String,
    /// The converted session's working directory (R4); `None` when it was
    /// written empty.
    pub cwd: Option<PathBuf>,
    /// How the ID and cwd were chosen, and any warnings.
    pub identity: ResolvedIdentity,
    /// What R8 requires every result to report.
    pub fidelity: FidelityReport,
    /// The agent version the converted session is stamped with, for targets
    /// whose format carries one.
    pub target_version: Option<TargetVersion>,
    pub input_events: usize,
    /// Non-empty input lines that failed to parse.
    pub skipped_line_count: usize,
    /// Set when an AntiGravity input fell back to the lossy transcript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lossy_fallback: Option<LossyFallback>,
    pub output_bytes: usize,
    pub output_mime_type: &'static str,
    pub checksum: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeSessionImportResult {
    pub input: PathBuf,
    pub output: PathBuf,
    pub from: SessionFileAgent,
    pub output_events: usize,
    pub output_bytes: u64,
    pub output_mime_type: &'static str,
    pub checksum: String,
    /// Where the session came from (Fleet-Session-Archive.md Goal 3).
    pub provenance: ImportProvenance,
    pub mode: ConversionMode,
    /// Re-importing a grown file yields the frames written now, then more.
    pub prefix_stable: bool,
    pub stats: ImportStats,
    pub warnings: Vec<String>,
    /// The sub-agent transcripts imported as sessions of their own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sub_agents: Vec<NativeSessionImportResult>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AhrEventJson {
    Data {
        index: usize,
        timestamp_ns: u64,
        byte_offset: u64,
        data: String,
    },
    Snapshot {
        index: usize,
        timestamp_ns: u64,
        label: Option<String>,
    },
    Resize {
        index: usize,
        timestamp_ns: u64,
        cols: u16,
        rows: u16,
    },
    AgentEvent {
        index: usize,
        timestamp_ns: u64,
        event_idx: u32,
        event_kind_tag: u8,
        payload: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AhrRawRecordJson {
    Data {
        index: usize,
        timestamp_ns: u64,
        byte_offset: u64,
        byte_len: usize,
    },
    Resize {
        index: usize,
        timestamp_ns: u64,
        cols: u16,
        rows: u16,
    },
    Input {
        index: usize,
        timestamp_ns: u64,
        byte_len: usize,
    },
    Mark {
        index: usize,
        timestamp_ns: u64,
        code: u32,
        value: u32,
    },
    Snapshot {
        index: usize,
        timestamp_ns: u64,
        snapshot_id: u64,
        anchor_byte: u64,
        expected_event_index: Option<u32>,
        observed_event_index: u32,
        label: Option<String>,
    },
    AgentEvent {
        index: usize,
        timestamp_ns: u64,
        event_idx: u32,
        event_kind_tag: u8,
        payload_bytes: usize,
    },
    SnapshotManifest {
        index: usize,
        timestamp_ns: u64,
        json_bytes: usize,
    },
    SnapshotBlob {
        index: usize,
        timestamp_ns: u64,
        algorithm: String,
        hash: String,
        compressed: bool,
        compressed_size: u64,
        uncompressed_size: u64,
    },
    SnapshotIndex {
        index: usize,
        timestamp_ns: u64,
        entries: usize,
    },
}

#[derive(Debug, Clone, Serialize)]
struct AhrSummary {
    path: PathBuf,
    event_count: usize,
    raw_record_count: usize,
    data_events: usize,
    resize_events: usize,
    snapshot_events: usize,
    agent_events: usize,
    total_data_bytes: usize,
    raw_data_bytes: usize,
    raw_input_bytes: usize,
    raw_record_type_counts: BTreeMap<String, usize>,
    first_timestamp_ns: Option<u64>,
    last_timestamp_ns: Option<u64>,
}

pub(crate) struct NativeSessionRead {
    pub(crate) path: PathBuf,
    pub(crate) source_agent: SessionFileAgent,
    pub(crate) events: Vec<SessionFileEvent>,
    pub(crate) timeline: ObservedEventTimeline,
    /// Non-empty lines that failed to parse.
    pub(crate) skipped_lines: usize,
    /// The byte offsets of the entries the parser rejected, where it
    /// records them ([`ah_agents::session_watchers::EntryParseFailures`]).
    pub(crate) rejected_offsets: Vec<u64>,
    /// Indices into `events` of the tool results that completed no call and
    /// whose source does not say where the call is.
    pub(crate) orphan_tool_results: Vec<usize>,
    /// Indices into `events` of the tool results that completed no call
    /// because the call is outside the file: the source names the record
    /// that held it, and the file does not hold that record
    /// ([`ah_core::CALL_OUTSIDE_THIS_FILE`]). Kept like the orphans, with
    /// that provenance.
    pub(crate) results_with_call_outside_file: Vec<usize>,
    /// What the source says about its own ID and working directory.
    pub(crate) identity: SourceIdentity,
    /// The AntiGravity conversation database, when there is one.
    pub(crate) agy_database: Option<PathBuf>,
    /// The session of a SQLite store holding many (Goose `sessions.db`,
    /// OpenCode `opencode.db`) that the read was pinned to; `None` when it
    /// was not pinned (the store's most recently updated session is read).
    /// The import pipeline reads the same session's records
    /// ([`crate::session_import::convert_native_read`]).
    pub(crate) sqlite_session_id: Option<String>,
}

/// How [`read_native_session`] reads one input.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NativeReadOptions<'a> {
    pub(crate) source_agent: Option<SessionFileAgent>,
    /// `--agy-data-dir` roots, for the transcript a refused input names.
    pub(crate) agy_data_dirs: &'a [PathBuf],
    /// The AntiGravity conversation database, when resolution found it;
    /// otherwise it is looked up next to the transcript.
    pub(crate) agy_database: Option<&'a Path>,
    /// For a SQLite store holding many sessions (OpenCode `opencode.db`,
    /// Goose `sessions.db`): read this session instead of the most recently
    /// updated one.
    pub(crate) sqlite_session_id: Option<&'a str>,
}

/// Where a conversion writes.
#[derive(Debug, Clone)]
pub(crate) enum ConvertOutput {
    /// This file. For a stem-keyed target its name must be
    /// `<session-id>.<ext>`.
    File(PathBuf),
    /// `<dir>/<session-id>.<ext>`.
    Directory(PathBuf),
}

struct ConvertNativeSessionOptions<'a> {
    prepare: PrepareConversionOptions<'a>,
    overwrite: bool,
}

/// How [`prepare_native_conversion`] converts one input; shared by
/// `session-file convert` and `ah session migrate`.
pub(crate) struct PrepareConversionOptions<'a> {
    pub(crate) read: NativeReadOptions<'a>,
    pub(crate) target_agent: SessionFileAgent,
    pub(crate) identity: &'a IdentityOverrides,
    /// The input fell back to the lossy AntiGravity transcript.
    pub(crate) lossy_fallback: Option<LossyFallback>,
    pub(crate) up_to_event_index: Option<usize>,
    pub(crate) message: Option<&'a str>,
    /// `--target-version`; without it a Claude Code (Codex) target is stamped
    /// with the installed `claude --version` (`codex --version`)
    /// ([`resolve_target_version`]).
    pub(crate) target_version: Option<&'a str>,
}

/// Which version a converted session is stamped with, and where it came
/// from (R5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TargetVersion {
    pub version: String,
    pub source: TargetVersionSource,
    /// The binary asked, for an installed version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TargetVersionSource {
    /// `--target-version`.
    Flag,
    /// The installed agent's `--version`.
    Installed,
}

impl std::fmt::Display for TargetVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.source, &self.binary) {
            (TargetVersionSource::Flag, _) => write!(f, "{} (from --target-version)", self.version),
            (TargetVersionSource::Installed, Some(binary)) => {
                write!(
                    f,
                    "{} (from `{} --version`)",
                    self.version,
                    binary.display()
                )
            }
            (TargetVersionSource::Installed, None) => {
                write!(f, "{} (installed)", self.version)
            }
        }
    }
}

/// A converted session, generated in memory and not yet written anywhere.
pub(crate) struct PreparedConversion {
    pub(crate) input: PathBuf,
    pub(crate) from: SessionFileAgent,
    pub(crate) to: SessionFileAgent,
    pub(crate) identity: ResolvedIdentity,
    pub(crate) fidelity: FidelityReport,
    pub(crate) content: SessionFileContent,
    pub(crate) input_events: usize,
    pub(crate) skipped_line_count: usize,
    pub(crate) lossy_fallback: Option<LossyFallback>,
    pub(crate) target_version: Option<TargetVersion>,
    /// The source's own session ID (before `--session-id`), e.g. the
    /// AntiGravity conversation ID, for live-source detection (R6).
    pub(crate) source_session_id: Option<String>,
}

impl PreparedConversion {
    /// The result of writing this conversion to `output`.
    pub(crate) fn into_result(self, output: PathBuf) -> NativeSessionConvertResult {
        NativeSessionConvertResult {
            input: self.input,
            output,
            from: self.from,
            to: self.to,
            session_id: self.identity.session_id.clone(),
            cwd: self.identity.cwd.clone(),
            identity: self.identity,
            fidelity: self.fidelity,
            target_version: self.target_version,
            input_events: self.input_events,
            skipped_line_count: self.skipped_line_count,
            lossy_fallback: self.lossy_fallback,
            output_bytes: self.content.bytes.len(),
            output_mime_type: self.content.mime_type,
            checksum: self.content.checksum,
        }
    }
}

impl SessionFileArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        match self.command {
            SessionFileCommands::List(args) => args.run(json).await,
            SessionFileCommands::Inspect(args) => args.run(json).await,
            SessionFileCommands::Convert(args) => args.run(json).await,
            SessionFileCommands::InspectAhr(args) => args.run(json).await,
            SessionFileCommands::Audit(args) => args.run(json).await,
            SessionFileCommands::WriterHelper => {
                // A local operation on the request it is handed: no daemon,
                // no configuration.
                ah_agents::session_writer_helper::serve_stream(
                    std::io::stdin().lock(),
                    std::io::stdout().lock(),
                )
                .map_err(Into::into)
            }
        }
    }
}

impl SessionFileListArgs {
    async fn run(self, json: bool) -> Result<()> {
        let discovered = resolve_session_inputs(
            &self.path,
            self.agent,
            &self.source,
            InputScope::DiscoverDirectories,
        )?
        .into_iter()
        .filter_map(|input| {
            input.warn_if_lossy();
            Some(DiscoveredSessionFile {
                path: input.path,
                agent: input.agent?,
                lossy_fallback: input.lossy_fallback,
            })
        })
        .collect::<Vec<_>>();
        if json {
            print_json(&discovered)
        } else {
            for item in discovered {
                write_stdout_line(format!("{}\t{}", item.agent.as_str(), item.path.display()))?;
            }
            Ok(())
        }
    }
}

impl SessionFileInspectArgs {
    async fn run(self, json: bool) -> Result<()> {
        let mut inputs =
            resolve_session_inputs(&self.path, self.agent, &self.source, InputScope::OneFile)?;
        let input = inputs.pop().context("source reference resolved to no input")?;
        input.warn_if_lossy();
        let session = read_native_session(
            &input.path,
            NativeReadOptions {
                source_agent: input.agent.or(self.agent),
                agy_data_dirs: &self.source.agy_data_dirs,
                agy_database: input.agy_database.as_deref(),
                sqlite_session_id: None,
            },
        )
        .await?;
        warn_skipped_lines(&session);
        for warning in &session.identity.warnings {
            let _ = write_stderr_line(format!("warning: {warning}"));
        }
        if self.events {
            if json {
                print_json(&session.events)
            } else {
                for event in session.events {
                    write_stdout_line(serde_json::to_string(&event)?)?;
                }
                Ok(())
            }
        } else {
            let mut summary = native_session_summary(&session);
            summary.lossy_fallback = input.lossy_fallback;
            if json {
                print_json(&summary)
            } else {
                write_stdout(format_native_session_summary(&summary))
            }
        }
    }
}

impl SessionFileConvertArgs {
    async fn run(self, json: bool) -> Result<()> {
        let inputs = resolve_session_inputs(
            &self.input,
            self.from,
            &self.source,
            InputScope::DiscoverDirectories,
        )?;
        if inputs.is_empty() {
            return Err(no_session_files_error(&self.input, self.from));
        }
        let output_is_dir = self.output.exists() && self.output.is_dir();
        if inputs.len() > 1 && !output_is_dir {
            bail!(
                "converting {} session files requires --output to name an existing directory",
                inputs.len()
            );
        }
        if inputs.len() > 1 && self.identity.session_id.is_some() {
            bail!(
                "--session-id names one session, but {} resolves to {} session files; convert \
                 them one at a time",
                self.input.display(),
                inputs.len()
            );
        }
        let overrides = self.identity.overrides();

        let mut results = Vec::with_capacity(inputs.len());
        for input in inputs {
            input.warn_if_lossy();
            let output = if output_is_dir {
                ConvertOutput::Directory(self.output.clone())
            } else {
                ConvertOutput::File(self.output.clone())
            };
            let result = convert_native_session_file(
                &input.path,
                output,
                ConvertNativeSessionOptions {
                    prepare: PrepareConversionOptions {
                        read: NativeReadOptions {
                            source_agent: input.agent.or(self.from),
                            agy_data_dirs: &self.source.agy_data_dirs,
                            agy_database: input.agy_database.as_deref(),
                            sqlite_session_id: None,
                        },
                        target_agent: self.to,
                        identity: &overrides,
                        lossy_fallback: input.lossy_fallback.clone(),
                        up_to_event_index: self.up_to_event_index,
                        message: self.message.as_deref(),
                        target_version: self.target_version.as_deref(),
                    },
                    overwrite: self.overwrite,
                },
            )
            .await?;
            results.push(result);
        }

        if json {
            print_json(&results)
        } else {
            for result in results {
                write_stdout(format_convert_result(&result))?;
            }
            Ok(())
        }
    }
}

impl SessionFileInspectAhrArgs {
    async fn run(self, json: bool) -> Result<()> {
        if self.prevented_halts {
            require_ahr_block_header(&self.path)?;
            let events = read_ahr_events(&self.path)?;
            let report = PreventedHaltsReport::from_episodes(
                &ah_tui::replay::recording_prevented_halt_episodes(&events),
            );
            if json {
                print_json(&report)
            } else {
                write_stdout(format_prevented_halts_report(&report))
            }
        } else if self.raw_records {
            let records = read_ahr_records(&self.path)?;
            let iter = records.iter().enumerate().take(self.limit.unwrap_or(usize::MAX));
            if json {
                let values = iter.map(ahr_raw_record_json).collect::<Vec<_>>();
                print_json(&values)
            } else {
                for value in iter.map(ahr_raw_record_json) {
                    write_stdout_line(serde_json::to_string(&value)?)?;
                }
                Ok(())
            }
        } else if self.events {
            let events = read_ahr_events(&self.path)?;
            let iter = events.iter().enumerate().take(self.limit.unwrap_or(usize::MAX));
            if json {
                let values = iter.map(ahr_event_json).collect::<Vec<_>>();
                print_json(&values)
            } else {
                for value in iter.map(ahr_event_json) {
                    write_stdout_line(serde_json::to_string(&value)?)?;
                }
                Ok(())
            }
        } else {
            let events = read_ahr_events(&self.path)?;
            let records = read_ahr_records(&self.path)?;
            let summary = summarize_ahr_file(&self.path, &events, &records);
            if json {
                print_json(&summary)
            } else {
                write_stdout(format_ahr_summary(&summary))
            }
        }
    }
}

async fn convert_native_session_file(
    input: &Path,
    output: ConvertOutput,
    options: ConvertNativeSessionOptions<'_>,
) -> Result<NativeSessionConvertResult> {
    let target = options.prepare.target_agent;
    let (prepared, output) = prepare_native_conversion(input, options.prepare, |identity| {
        target_output_path(output, &identity.session_id, target)
    })
    .await?;
    write_session_content(&output, &prepared.content, options.overwrite)?;
    print_identity_warnings(&prepared.identity);
    Ok(prepared.into_result(output))
}

/// Read `input` and convert it in memory for `options.target_agent`, without
/// writing anything.
///
/// Everything that can refuse the conversion runs before the (possibly slow)
/// version probe and generation: identity (R3, R4), then `place`, which
/// decides where the result goes from the resolved identity and may refuse
/// it (an output name that differs from the session ID, an ID already in the
/// target store), then the target version and the writer.
pub(crate) async fn prepare_native_conversion<T>(
    input: &Path,
    options: PrepareConversionOptions<'_>,
    place: impl FnOnce(&ResolvedIdentity) -> Result<T>,
) -> Result<(PreparedConversion, T)> {
    let session = read_native_session(input, options.read).await?;
    warn_skipped_lines(&session);
    let target = options.target_agent;
    let identity = resolve_target_identity(&session.identity, options.identity, target)?;
    let placed = place(&identity)?;
    let target_version = resolve_target_version(target, options.target_version).await?;
    let writer = writer_for_agent(target, target_version.as_ref())?;

    let mut timeline = session.timeline.clone();
    timeline.agent_type = target.to_agent_type();
    timeline.session.session_id = identity.session_id.clone();
    timeline.session.cwd = identity.cwd_or_empty();
    let boundary = options.up_to_event_index.unwrap_or(timeline.len());
    let mut content = writer.generate_session_file(&timeline, boundary, &timeline.session)?;
    if let Some(message) = options.message {
        writer.inject_message(&mut content, message)?;
    }
    let mut fidelity = FidelityReport::new(
        &identity,
        session.events.len(),
        session.timeline.events.len(),
        session.skipped_lines,
        options.lossy_fallback.is_some(),
        timeline_tool_names(&session.timeline),
    );
    // R7: still-active work, with what the target does with each item.
    fidelity.live_state = read_live_state(&session)
        .map(|items| session_live_state::with_dispositions(items, &target.to_agent_type()));
    let prepared = PreparedConversion {
        source_session_id: session.source_session_id(),
        input: session.path,
        from: session.source_agent,
        to: target,
        identity,
        fidelity,
        content,
        input_events: session.events.len(),
        skipped_line_count: session.skipped_lines,
        lossy_fallback: options.lossy_fallback,
        target_version,
    };
    Ok((prepared, placed))
}

/// Print the identity warnings (R3, R4) on stderr.
pub(crate) fn print_identity_warnings(identity: &ResolvedIdentity) {
    for warning in &identity.warnings {
        // Best effort: a warning that cannot be written must not fail the
        // command it accompanies.
        let _ = write_stderr_line(format!("warning: {warning}"));
    }
}

/// The version a `target` session is stamped with (R5, T10).
///
/// `--target-version` wins. Otherwise a Claude Code (Codex) target gets the
/// version of the installed `claude` (`codex`): the first on `PATH`, the one
/// the printed resume command runs. When that cannot be determined the
/// conversion fails, naming `--target-version`, rather than stamping a
/// placeholder. The other writers stamp no version.
pub(crate) async fn resolve_target_version(
    target: SessionFileAgent,
    flag: Option<&str>,
) -> Result<Option<TargetVersion>> {
    if let Some(flag) = flag {
        let version = flag.trim();
        if version.is_empty() {
            bail!("--target-version must not be empty");
        }
        return Ok(Some(TargetVersion {
            version: version.to_string(),
            source: TargetVersionSource::Flag,
            binary: None,
        }));
    }
    let installed = match target {
        SessionFileAgent::ClaudeCode => {
            claude_installed_version::installed_claude_version().await.map_err(|err| {
                anyhow!(
                    "cannot determine the installed Claude Code version: {err}. A converted \
                     Claude Code session is stamped with the version of the `claude` that will \
                     resume it; install Claude Code, or pass --target-version <version> (the \
                     `claude --version` of the machine that will resume it)"
                )
            })?
        }
        SessionFileAgent::Codex => {
            codex_installed_version::installed_codex_version().await.map_err(|err| {
                anyhow!(
                    "cannot determine the installed Codex version: {err}. A converted Codex \
                     session records the `cli_version` of the `codex` that will resume it; \
                     install Codex, or pass --target-version <version> (the `codex --version` \
                     of the machine that will resume it)"
                )
            })?
        }
        _ => return Ok(None),
    };
    let (binary, version) = installed;
    Ok(Some(TargetVersion {
        version,
        source: TargetVersionSource::Installed,
        binary: Some(binary),
    }))
}

/// Resolve the converted session's ID and working directory for `target`
/// (R3, R4).
pub(crate) fn resolve_target_identity(
    source: &SourceIdentity,
    overrides: &IdentityOverrides,
    target: SessionFileAgent,
) -> Result<ResolvedIdentity> {
    Ok(session_identity::resolve_identity(
        source,
        overrides,
        TargetIdentityRules::for_agent(&target.to_agent_type()),
        target.as_str(),
    )?)
}

/// The file a conversion writes: `<dir>/<session-id>.<ext>` for a directory;
/// an explicit file as given, refused for a stem-keyed target when its name
/// is not the session ID (R3).
pub(crate) fn target_output_path(
    output: ConvertOutput,
    session_id: &str,
    target: SessionFileAgent,
) -> Result<PathBuf> {
    let extension = target.default_extension();
    match output {
        ConvertOutput::Directory(dir) => {
            // The ID may come from the source's own metadata (an AHR or a
            // native file someone else wrote), and the file name is made from
            // it: refuse one that would name a file outside `dir`.
            let name = session_identity::output_file_name(session_id, extension);
            let mut components = Path::new(&name).components();
            let single_file_name = matches!(
                (components.next(), components.next()),
                (Some(std::path::Component::Normal(_)), None)
            );
            if session_id.is_empty() || session_id.contains(['/', '\\']) || !single_file_name {
                bail!(
                    "session ID {session_id:?} cannot name a file in {}; pass --session-id \
                     <id> or --output <file>",
                    dir.display()
                );
            }
            Ok(dir.join(name))
        }
        ConvertOutput::File(file) => {
            session_identity::check_output_file_name(
                &file,
                session_id,
                extension,
                TargetIdentityRules::for_agent(&target.to_agent_type()),
                target.as_str(),
            )?;
            Ok(file)
        }
    }
}

/// The tool names of the timeline's tool calls, as the source wrote them.
fn timeline_tool_names(timeline: &ObservedEventTimeline) -> impl Iterator<Item = &str> {
    timeline.events.iter().filter_map(|event| match &event.kind {
        ObservedEventKind::ToolExecution { tool_name, .. } => Some(tool_name.as_str()),
        _ => None,
    })
}

/// The text result of one conversion: the conversion, then the identity and
/// fidelity report (R8).
pub fn format_convert_result(result: &NativeSessionConvertResult) -> String {
    format!(
        "{} -> {} ({}, {} bytes)\n{}",
        result.input.display(),
        result.output.display(),
        result.to.as_str(),
        result.output_bytes,
        session_identity::format_identity_report(&result.identity, &result.fidelity)
    )
}

/// The text result of one import: a line per recording written (the session,
/// then each sub-agent), with its provenance.
pub fn format_import_result(result: &NativeSessionImportResult) -> String {
    let mut text = String::new();
    for result in std::iter::once(result).chain(result.sub_agents.iter()) {
        let provenance = &result.provenance;
        let parent = provenance
            .parent_native_session_id
            .as_deref()
            .map(|parent| format!(", parent {parent}"))
            .unwrap_or_default();
        text.push_str(&format!(
            "{} -> {} ({} session {}{parent}, {} events, {} raw native records, {} bytes)\n",
            result.input.display(),
            result.output.display(),
            result.from.as_str(),
            provenance.native_session_id,
            result.output_events,
            result.stats.raw_records,
            result.output_bytes
        ));
    }
    text
}

/// Export an AHR recording as a native session file. The session's ID and
/// working directory follow R3/R4 ([`SessionIdentityArgs`]); without
/// `output` the file is written next to the recording as
/// `<session-id>.<ext>`.
pub async fn export_ahr_to_native_session_file(
    input: &Path,
    format: &str,
    output: Option<&Path>,
    overrides: &IdentityOverrides,
    target_version: Option<&str>,
) -> Result<NativeSessionConvertResult> {
    let target_agent = SessionFileAgent::from_export_format(format)?;
    let events = read_ahr_events(input)?;
    let (mut timeline, source_identity) =
        ahr_events_to_timeline(input, target_agent.to_agent_type(), &events)?;
    if timeline.is_empty() {
        let raw_record_count = read_ahr_records(input)?.len();
        if raw_record_count > 0 {
            bail!(
                "{} contains {} raw AHR records but no native-agent timeline events; inspect it with `ah session-file inspect-ahr {}` or `ah session-file inspect-ahr --raw-records {}` instead of exporting it as a {} session file",
                input.display(),
                raw_record_count,
                input.display(),
                input.display(),
                target_agent.as_str()
            );
        }
    }
    let identity = resolve_target_identity(&source_identity, overrides, target_agent)?;
    let output = match output {
        Some(output) => ConvertOutput::File(output.to_path_buf()),
        None => ConvertOutput::Directory(input.parent().map(Path::to_path_buf).unwrap_or_default()),
    };
    let output = target_output_path(output, &identity.session_id, target_agent)?;
    let target_version = resolve_target_version(target_agent, target_version).await?;
    let writer = writer_for_agent(target_agent, target_version.as_ref())?;
    timeline.session.session_id = identity.session_id.clone();
    timeline.session.cwd = identity.cwd_or_empty();
    let content = writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;
    write_session_content(&output, &content, false)?;
    print_identity_warnings(&identity);
    let fidelity = FidelityReport::new(
        &identity,
        events.len(),
        timeline.len(),
        0,
        false,
        timeline_tool_names(&timeline),
    );
    let prepared = PreparedConversion {
        input: input.to_path_buf(),
        from: target_agent,
        to: target_agent,
        identity,
        fidelity,
        content,
        input_events: timeline.len(),
        skipped_line_count: 0,
        lossy_fallback: None,
        target_version,
        source_session_id: None,
    };
    Ok(prepared.into_result(output))
}

/// Import the native session file at `input` as a local AHR recording,
/// detecting its format when `source_agent` is `None`.
///
/// See [`import_native_session_file_to_ahr_with`].
pub async fn import_native_session_file_to_ahr(
    input: &Path,
    source_agent: Option<SessionFileAgent>,
    output: Option<&Path>,
) -> Result<NativeSessionImportResult> {
    let options = ImportOptions {
        source_agent,
        ..ImportOptions::default()
    };
    import_native_session_file_to_ahr_with(input, &options, output).await
}

/// Import the native session file at `input` as a local AHR recording
/// (`specs/Fleet-Session-Archive.md` §3, §6), and each of its sub-agent
/// transcripts as a recording of its own.
///
/// The recording is written to `output`, by default `<stem>.ahr` next to
/// the input. A sub-agent transcript `<file>.jsonl` is written to
/// `<output without .ahr>.subagents/<file>.ahr`. No existing file is
/// overwritten: every output path is checked before anything is written.
pub async fn import_native_session_file_to_ahr_with(
    input: &Path,
    options: &ImportOptions,
    output: Option<&Path>,
) -> Result<NativeSessionImportResult> {
    let output = output
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_native_import_output_filename(input));
    // One origin for the session and its sub-agents.
    let options = ImportOptions {
        origin_host: Some(options.origin_host.clone().unwrap_or_else(local_host_name)),
        ..options.clone()
    };
    let session = convert_native_session(input, &options).await?;
    let sub_options = ImportOptions {
        source_agent: Some(session.provenance.agent),
        ..options.clone()
    };
    let mut sub_agents = Vec::new();
    for transcript in sub_agent_transcripts(session.provenance.agent, input)? {
        let sub_output = sub_agent_output_path(&output, &transcript);
        let converted = convert_native_session(&transcript, &sub_options).await?;
        sub_agents.push((transcript, sub_output, converted));
    }
    for path in std::iter::once(&output).chain(sub_agents.iter().map(|(_, path, _)| path)) {
        if path.exists() {
            bail!(
                "refusing to overwrite existing AHR output {}; choose a different --output path",
                path.display()
            );
        }
    }

    let mut result = write_import_result(input, output, session)?;
    for (transcript, sub_output, converted) in sub_agents {
        result.sub_agents.push(write_import_result(&transcript, sub_output, converted)?);
    }
    Ok(result)
}

/// Write `session` to `output` and describe the result.
fn write_import_result(
    input: &Path,
    output: PathBuf,
    session: ConvertedSession,
) -> Result<NativeSessionImportResult> {
    write_frames_to_ahr(&session.frames, &output)?;
    for warning in &session.warnings {
        let _ = write_stderr_line(format!("warning: {warning}"));
    }
    let output_content = std::fs::read(&output)
        .with_context(|| format!("failed to read imported AHR {}", output.display()))?;
    Ok(NativeSessionImportResult {
        input: input.to_path_buf(),
        output,
        from: session.provenance.agent,
        output_events: session.frames.len(),
        output_bytes: output_content.len() as u64,
        output_mime_type: "application/vnd.agent-harbor.ahr",
        checksum: SessionFileContent::compute_checksum(&output_content),
        provenance: session.provenance,
        mode: session.mode,
        prefix_stable: session.prefix_stable,
        stats: session.stats,
        warnings: session.warnings,
        sub_agents: Vec::new(),
    })
}

/// Where a sub-agent transcript of a session imported to `parent_output` is
/// written: `<parent_output without .ahr>.subagents/<transcript stem>.ahr`.
fn sub_agent_output_path(parent_output: &Path, transcript: &Path) -> PathBuf {
    let parent_stem = parent_output.file_stem().and_then(|stem| stem.to_str()).unwrap_or("session");
    let stem = transcript.file_stem().and_then(|stem| stem.to_str()).unwrap_or("sub-agent");
    parent_output
        .with_file_name(format!("{parent_stem}.subagents"))
        .join(format!("{stem}.ahr"))
}

fn default_native_import_output_filename(input: &Path) -> PathBuf {
    let file_name = input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or("session");
    input.with_file_name(format!("{file_name}.ahr"))
}

/// The observed timeline of the AHR recording at `path`: what this host's
/// recorder captured of a session's run, as the native-session exporter reads
/// it. A hosted branch's child is launched with the user turns of its parent's
/// timeline, read on the parent's executor
/// (`crate::server::executor_workspace`, `SessionConversation`).
pub(crate) fn recorded_timeline(path: &Path) -> Result<ObservedEventTimeline> {
    let events = read_ahr_events(path)?;
    let (timeline, _) =
        ahr_events_to_timeline(path, AgentType::Unknown("recorded".to_string()), &events)?;
    Ok(timeline)
}

/// What reading an AHR recording into a timeline kept and what it left out:
/// the coverage an AHR import reports (`specs/Agent-Session-Supervision.md`
/// §7.3: the covered AHR sequence, the unsupported event types, whether the
/// result is lossless).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AhrReadCoverage {
    /// Agent-event records in the recording.
    pub agent_events: usize,
    /// The highest AHR event sequence (`event_idx`) read: the history is
    /// covered up to and including it. `None` for a recording without agent
    /// events.
    pub covered_event_seq: Option<u64>,
    /// Events of the timeline the writer receives.
    pub timeline_events: usize,
    /// Tool results joined to their call by `tool_execution_id`.
    pub paired_tool_results: usize,
    /// Tool results whose call is not in the recording, kept on their own
    /// (`ObservedEventKind::tool_result_without_call`).
    pub unpaired_tool_results: usize,
    /// Tool calls no result in the recording completes (the recording
    /// ended, or the turn was interrupted, before it): dangling calls. Each
    /// is kept with the reserved "no result" marker
    /// (`ah_core::ToolResult::no_result`), never as a successful empty
    /// result, and the target's writer handles it as the agent's declared
    /// dangling-tool-call handling says ([`Self::dangling_tool_call_handling`]).
    pub dangling_tool_calls: usize,
    /// How the target's writer handles the dangling calls of this import
    /// (`ah_agents::session_writer_registry::DanglingCallHandling`: `dropped`,
    /// or `closed_as_interrupted`). `None` until an import records it
    /// ([`Self::record_dangling_tool_call_handling`]) and when there are no
    /// dangling calls.
    pub dangling_tool_call_handling: Option<String>,
    /// Native records `ah session import` carried raw (no conversation
    /// content of their own; they are not written to the target).
    pub raw_native_records: usize,
    /// The session's account handoffs (`SessionAccountHandoff`): its exposure
    /// record, which travels with the session to a session row (a seed's, a
    /// migrated session's) and is no part of the history a model receives,
    /// so it is not a loss (`specs/Persistent-Agents.md` § Seeding a
    /// session). An imported session's recording carries one, frame 2
    /// (`specs/Fleet-Session-Archive.md` §3).
    pub account_handoffs: usize,
    /// Agent events that map to no timeline event, by `SessionEvent` type
    /// (lifecycle, status, LLM-request and the other non-conversation kinds).
    pub not_imported: BTreeMap<String, usize>,
    /// Timeline events the target's writer loses from the history its model
    /// receives, by loss (`thinking`, `text_after_tool_result`, …;
    /// `ah_agents::session_writer_registry::WriterLoss`). Empty until an
    /// import records them for its target
    /// ([`Self::record_writer_losses`]).
    pub writer_losses: BTreeMap<String, usize>,
    /// The source tool names the target's writer renames to its own tools,
    /// with the name it writes. Empty until an import records them
    /// ([`Self::record_tool_renames`]).
    pub renamed_tools: BTreeMap<String, String>,
}

impl AhrReadCoverage {
    /// Whether every agent event reached the history the target receives.
    /// Conservative: a raw native record, an event type the writers have no
    /// form for, or content the target's writer omits makes the import
    /// lossy, even when the record held no conversation content.
    pub fn lossless(&self) -> bool {
        self.raw_native_records == 0
            && self.not_imported.is_empty()
            && self.writer_losses.is_empty()
    }

    /// Record what the target's writer leaves out of the timeline it is
    /// given (`AhrImportCapability::losses_in`).
    pub fn record_writer_losses(
        &mut self,
        omitted: &BTreeMap<ah_agents::session_writer_registry::WriterLoss, usize>,
    ) {
        self.writer_losses = omitted
            .iter()
            .map(|(content, count)| (content.as_str().to_string(), *count))
            .collect();
    }

    /// Record how the target's writer handles the dangling calls of the
    /// import (`WriterFidelity::dangling_tool_calls`). Nothing is recorded
    /// when the recording has none.
    pub fn record_dangling_tool_call_handling(
        &mut self,
        handling: ah_agents::session_writer_registry::DanglingCallHandling,
    ) {
        self.dangling_tool_call_handling =
            (self.dangling_tool_calls > 0).then(|| handling.as_str().to_string());
    }

    /// Record the tool names the target's writer renames
    /// (`ah_agents::session_writer_registry::WriterFidelity::renamed_tools`).
    pub fn record_tool_renames(&mut self, renamed: BTreeMap<String, String>) {
        self.renamed_tools = renamed;
    }
}

/// The timeline of an AHR recording, and what its `SessionInfo` events and
/// path say about its identity. The process working directory is never
/// consulted (R4): without a recorded cwd the timeline's is empty.
fn ahr_events_to_timeline(
    path: &Path,
    target_agent_type: AgentType,
    events: &[AhrEvent],
) -> Result<(ObservedEventTimeline, SourceIdentity)> {
    ahr_events_to_timeline_with_coverage(path, target_agent_type, events)
        .map(|(timeline, identity, _)| (timeline, identity))
}

/// [`ahr_events_to_timeline`], with what the read kept and left out.
///
/// A `ToolUse` and the `ToolResult` that carries its `tool_execution_id` are
/// one call: the result completes the `ToolExecution` the call produced, as
/// a native transcript's reader pairs them (`specs/Native-Session-Migration.md`
/// R2), so a writer emits the call with its output. A result whose call is not
/// in the recording is kept on its own, with the call's ID. A call no result
/// completes is dangling: it keeps the reserved "no result" marker
/// ([`ah_core::ToolResult::no_result`]) it was read with, never an empty
/// success (`specs/Fleet-Session-Archive.md` §5, "Read"). A `Thought` is
/// thinking only when its `reasoning` is the recorder's thinking marker
/// ([`crate::session_import::THINKING_REASONING`]); any other `Thought` is
/// assistant text, which is how the live recorder and `ah session import`
/// write it.
pub(crate) fn ahr_events_to_timeline_with_coverage(
    path: &Path,
    target_agent_type: AgentType,
    events: &[AhrEvent],
) -> Result<(ObservedEventTimeline, SourceIdentity, AhrReadCoverage)> {
    let mut identity = SourceIdentity {
        path_session_id: session_identity::ahr_path_session_id(path),
        ..SourceIdentity::default()
    };
    let mut metadata = SessionMetadata::new(
        identity.path_session_id.clone().unwrap_or_default(),
        PathBuf::new(),
    );
    let mut coverage = AhrReadCoverage::default();
    let mut kinds: Vec<(String, ObservedEventKind, DateTime<Utc>, u64)> = Vec::new();
    // The open calls of the recording, by `tool_execution_id`: the index of
    // their `ToolExecution` in `kinds`.
    let mut calls: HashMap<String, usize> = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        let AhrEvent::AgentEvent {
            ts_ns,
            event_idx,
            event_kind_tag,
            payload,
        } = event
        else {
            continue;
        };
        coverage.agent_events += 1;
        coverage.covered_event_seq =
            Some(coverage.covered_event_seq.unwrap_or(0).max(u64::from(*event_idx)));
        let decoded = match ahr_agent_event_payload_to_observed_kind(*event_kind_tag, payload)? {
            DecodedAhrPayload::Kind(kind) => kind,
            DecodedAhrPayload::ToolUse { kind, execution_id } => {
                if !execution_id.is_empty() {
                    calls.insert(execution_id, kinds.len());
                }
                kind
            }
            DecodedAhrPayload::RawNativeRecord => {
                coverage.raw_native_records += 1;
                continue;
            }
            DecodedAhrPayload::NotImported(event_type) => {
                *coverage.not_imported.entry(event_type).or_default() += 1;
                continue;
            }
            DecodedAhrPayload::AccountHandoff => {
                coverage.account_handoffs += 1;
                continue;
            }
        };
        // A result completes the call it names, when the recording holds it.
        if let Some(call_index) = decoded.tool_result_call_id().and_then(|id| calls.remove(id)) {
            if let (
                ObservedEventKind::ToolExecution { result, .. },
                Some((_, ObservedEventKind::ToolExecution { result: slot, .. }, _, _)),
            ) = (&decoded, kinds.get_mut(call_index))
            {
                *slot = result.clone();
                coverage.paired_tool_results += 1;
                continue;
            }
        }
        if decoded.tool_result_call_id().is_some() {
            coverage.unpaired_tool_results += 1;
        }
        if let ObservedEventKind::SessionInfo {
            session_id,
            cwd,
            metadata: agent_metadata,
        } = &decoded
        {
            if !session_id.is_empty() {
                metadata.session_id = session_id.clone();
                identity.metadata_session_id.get_or_insert_with(|| session_id.clone());
            }
            if !cwd.is_empty() {
                metadata.cwd = PathBuf::from(cwd);
                if identity.metadata_cwds.is_empty() {
                    identity.metadata_cwds.push(PathBuf::from(cwd));
                }
            }
            if let Some(model) = agent_metadata.get("model").and_then(|value| value.as_str()) {
                metadata.model = Some(model.to_string());
            }
            if let Some(provider) = agent_metadata.get("provider").and_then(|value| value.as_str())
            {
                metadata.provider = Some(provider.to_string());
            }
        }
        kinds.push((
            format!("ahr-{event_idx}-{index}"),
            decoded,
            ns_to_datetime(*ts_ns),
            *event_idx as u64,
        ));
    }
    let mut timeline = ObservedEventTimeline::new(target_agent_type, metadata);
    for (event_id, kind, detected_at, pty_byte_offset) in kinds {
        timeline.push_event(ObservedEvent::with_timestamps(
            event_id,
            kind,
            detected_at,
            None,
            pty_byte_offset,
        ));
    }
    coverage.dangling_tool_calls = timeline
        .events
        .iter()
        .filter(|event| {
            matches!(&event.kind, ObservedEventKind::ToolExecution { result, .. }
                if result.is_no_result())
        })
        .count();
    coverage.timeline_events = timeline.len();
    Ok((timeline, identity, coverage))
}

/// Where an AHR recording's **latest completed turn** ends, the cut a seed
/// takes (`specs/Persistent-Agents.md` § Seeding a session, "The cut, the
/// task and the loss notice"): the prefix ending at the last agent message
/// that follows a user input with no tool call of that turn still open.
///
/// A turn runs from one user input to the next. Its last agent message ends
/// it as a completed turn when no call the turn opened is still open there
/// and the turn opens no call after it; a turn that ends with an open call or
/// with no agent message after its last call is in flight, and is left out
/// with everything after the previous completed turn. A later user input
/// with no answer yet is left out too. Thinking is not an agent message.
///
/// Events are decoded with the reader every import uses
/// ([`ahr_events_to_timeline_with_coverage`]), so a call and its result are
/// paired by `tool_execution_id` exactly as the import pairs them.
///
/// Returns `(end, event_idx)`: the cut is `events[..end]`, and `event_idx`
/// is its highest agent-event sequence, the seed's covered sequence. `None`
/// for a recording with no completed turn.
///
/// # Errors
///
/// An agent-event payload the reader cannot decode.
pub(crate) fn latest_completed_turn_cut(events: &[AhrEvent]) -> Result<Option<(usize, u64)>> {
    // The candidate end of the turn being read: the position and sequence of
    // its last agent message, valid only while no call opened after it.
    let mut candidate: Option<(usize, u64)> = None;
    let mut completed: Option<(usize, u64)> = None;
    let mut in_turn = false;
    let mut open_calls: HashSet<String> = HashSet::new();
    // Calls without a `tool_execution_id` cannot be paired; one counts as
    // open until the turn ends.
    let mut unnamed_open_calls = 0usize;
    let settle = |candidate: Option<(usize, u64)>,
                  open: &HashSet<String>,
                  unnamed: usize,
                  completed: &mut Option<(usize, u64)>| {
        if let Some(end) = candidate.filter(|_| open.is_empty() && unnamed == 0) {
            *completed = Some(end);
        }
    };
    for (index, event) in events.iter().enumerate() {
        let AhrEvent::AgentEvent {
            event_idx,
            event_kind_tag,
            payload,
            ..
        } = event
        else {
            continue;
        };
        let decoded = match ahr_agent_event_payload_to_observed_kind(*event_kind_tag, payload)? {
            DecodedAhrPayload::Kind(kind) => kind,
            DecodedAhrPayload::ToolUse { execution_id, .. } => {
                if in_turn {
                    if execution_id.is_empty() {
                        unnamed_open_calls += 1;
                    } else {
                        open_calls.insert(execution_id);
                    }
                    // A call after the candidate means the turn went on.
                    candidate = None;
                }
                continue;
            }
            DecodedAhrPayload::RawNativeRecord
            | DecodedAhrPayload::NotImported(_)
            | DecodedAhrPayload::AccountHandoff => continue,
        };
        if let Some(call) = decoded.tool_result_call_id() {
            open_calls.remove(call);
            continue;
        }
        match decoded {
            ObservedEventKind::UserMessage { .. } => {
                if in_turn {
                    settle(candidate, &open_calls, unnamed_open_calls, &mut completed);
                }
                in_turn = true;
                candidate = None;
                open_calls.clear();
                unnamed_open_calls = 0;
            }
            ObservedEventKind::AgentMessage {
                is_thinking: false, ..
            } if in_turn => {
                // An answer given while a call is still open does not end
                // the turn.
                candidate = (open_calls.is_empty() && unnamed_open_calls == 0)
                    .then(|| (index + 1, u64::from(*event_idx)));
            }
            _ => {}
        }
    }
    if in_turn {
        settle(candidate, &open_calls, unnamed_open_calls, &mut completed);
    }
    Ok(completed)
}

/// What one AHR agent-event payload is to the timeline.
enum DecodedAhrPayload {
    /// A timeline event.
    Kind(ObservedEventKind),
    /// A tool call, with the `tool_execution_id` its result names.
    ToolUse {
        kind: ObservedEventKind,
        execution_id: String,
    },
    /// A native record `ah session import` carried raw.
    RawNativeRecord,
    /// A `SessionEvent` of this type, which maps to no timeline event.
    NotImported(String),
    /// The session's account handoff (`SessionEvent::SessionAccountHandoff`):
    /// its exposure record, which goes to a session row (a seed's, a
    /// migrated session's), never into the history a model receives.
    AccountHandoff,
}

fn ahr_agent_event_payload_to_observed_kind(
    event_kind_tag: u8,
    payload: &[u8],
) -> Result<DecodedAhrPayload> {
    if let Some(imported) = imported_payload_to_observed_kind(payload) {
        return Ok(match imported {
            Some(kind) => DecodedAhrPayload::Kind(kind),
            None => DecodedAhrPayload::RawNativeRecord,
        });
    }
    if let Ok(event) = serde_json::from_slice::<SessionEvent>(payload) {
        let execution_id = match &event {
            SessionEvent::ToolUse(tool) => Some(bytes_to_string(tool.tool_execution_id.clone())),
            _ => None,
        };
        if matches!(event, SessionEvent::SessionAccountHandoff(_)) {
            return Ok(DecodedAhrPayload::AccountHandoff);
        }
        let event_type = session_event_type_name(&event);
        return Ok(
            match (rest_session_event_to_observed_kind(event), execution_id) {
                (Some(kind), Some(execution_id)) => {
                    DecodedAhrPayload::ToolUse { kind, execution_id }
                }
                (Some(kind), None) => DecodedAhrPayload::Kind(kind),
                (None, _) => DecodedAhrPayload::NotImported(event_type),
            },
        );
    }
    if let Ok(kind) = serde_json::from_slice::<ObservedEventKind>(payload) {
        return Ok(DecodedAhrPayload::Kind(kind));
    }
    if let Ok(text) = std::str::from_utf8(payload) {
        if !text.trim().is_empty() {
            return Ok(DecodedAhrPayload::Kind(ObservedEventKind::AgentMessage {
                content: text.to_string(),
                is_thinking: false,
            }));
        }
    }
    bail!(
        "AHR agent event tag {} has a payload that is neither REST SessionEvent JSON nor ObservedEventKind JSON",
        event_kind_tag
    )
}

/// The wire `type` of a `SessionEvent` (`status`, `llm_request`, …), for the
/// coverage report.
fn session_event_type_name(event: &SessionEvent) -> String {
    serde_json::to_value(event)
        .ok()
        .and_then(|value| value.get("type").and_then(|kind| kind.as_str()).map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

/// What a payload that `ah session import` wrote with its extension object
/// ([`crate::session_import`]) means to the timeline: `Some(Some(_))` for
/// session information, `Some(None)` for a native record carried raw (which
/// is not conversation content), and `None` for any other payload, which is
/// decoded as usual. Without this, both would read as `[info]` and `[debug]`
/// agent messages.
fn imported_payload_to_observed_kind(payload: &[u8]) -> Option<Option<ObservedEventKind>> {
    // Only payloads that mention the key are parsed twice.
    let key = IMPORT_EXTENSION_FIELD.as_bytes();
    if !payload.windows(key.len()).any(|window| window == key) {
        return None;
    }
    let value = serde_json::from_slice::<serde_json::Value>(payload).ok()?;
    let extension = value.get(IMPORT_EXTENSION_FIELD)?.as_object()?;
    match extension.get("record").and_then(|record| record.as_str())? {
        SESSION_INFO_RECORD => {
            let text = |key: &str| {
                extension
                    .get(key)
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            Some(Some(ObservedEventKind::SessionInfo {
                session_id: text("native_session_id"),
                cwd: text("cwd"),
                metadata: serde_json::Value::Object(extension.clone()),
            }))
        }
        NATIVE_RECORD => Some(None),
        _ => None,
    }
}

fn rest_session_event_to_observed_kind(event: SessionEvent) -> Option<ObservedEventKind> {
    match event {
        SessionEvent::UserInput(input) => Some(ObservedEventKind::UserMessage {
            content: bytes_to_string(input.content),
        }),
        // Assistant text and thinking are both `Thought`s; the recorder marks
        // thinking in `reasoning` (`session_import::THINKING_REASONING`).
        SessionEvent::Thought(thought) => Some(ObservedEventKind::AgentMessage {
            is_thinking: thought.reasoning.as_deref()
                == Some(crate::session_import::THINKING_REASONING.as_bytes()),
            content: bytes_to_string(thought.thought),
        }),
        SessionEvent::Log(log) => {
            let level = match log.level {
                SessionLogLevel::Debug => "debug",
                SessionLogLevel::Info => "info",
                SessionLogLevel::Warn => "warn",
                SessionLogLevel::Error => "error",
            };
            Some(ObservedEventKind::AgentMessage {
                content: format!("[{level}] {}", bytes_to_string(log.message)),
                is_thinking: false,
            })
        }
        SessionEvent::Error(error) => Some(ObservedEventKind::AgentMessage {
            content: format!("[error] {}", bytes_to_string(error.message)),
            is_thinking: false,
        }),
        SessionEvent::Plan(plan) => Some(ObservedEventKind::AgentMessage {
            content: serde_json::to_string(&plan).unwrap_or_else(|_| "plan updated".to_string()),
            is_thinking: true,
        }),
        // A call carries no result until the `ToolResult` naming it completes
        // it (`ahr_events_to_timeline_with_coverage`); one that none does
        // stays dangling, with the reserved marker.
        SessionEvent::ToolUse(tool) => Some(ObservedEventKind::ToolExecution {
            tool_name: bytes_to_string(tool.tool_name),
            args: parse_json_bytes_or_string(tool.tool_args),
            result: ToolResult::no_result(),
            duration_ms: 0,
        }),
        SessionEvent::ToolResult(tool) => Some(ObservedEventKind::tool_result_without_call(
            bytes_to_string(tool.tool_name),
            bytes_to_string(tool.tool_execution_id),
            if matches!(tool.status, SessionToolStatus::Failed) {
                ToolResult::error(bytes_to_string(tool.tool_output))
            } else {
                ToolResult::success(bytes_to_string(tool.tool_output))
            },
        )),
        SessionEvent::FileEdit(edit) => Some(ObservedEventKind::FileModification {
            path: PathBuf::from(bytes_to_string(edit.file_path)),
            modification_type: FileModificationType::Modified,
            bytes_changed: edit.lines_added.saturating_add(edit.lines_removed) as u64,
        }),
        SessionEvent::FileRead(read) => Some(ObservedEventKind::TerminalCommand {
            command: "read_file".to_string(),
            args: vec![bytes_to_string(read.file_path)],
            exit_code: Some(0),
            stdout_bytes: 0,
            stderr_bytes: 0,
        }),
        SessionEvent::Workspace(workspace) => {
            if workspace.status == WorkspaceStatus::Ready {
                let cwd = workspace.mount_path.map(bytes_to_string).unwrap_or_default();
                Some(ObservedEventKind::SessionInfo {
                    session_id: String::new(),
                    cwd,
                    metadata: serde_json::json!({
                        "working_copy_mode": workspace.working_copy_mode.map(bytes_to_string),
                        "provider": workspace.provider.map(bytes_to_string),
                    }),
                })
            } else {
                None
            }
        }
        SessionEvent::Status(_)
        | SessionEvent::TurnComplete(_)
        | SessionEvent::Diff(_)
        | SessionEvent::SubAgent(_)
        | SessionEvent::Delegation(_)
        | SessionEvent::Orchestration(_)
        | SessionEvent::LlmRequest(_)
        | SessionEvent::ContextFiles(_)
        | SessionEvent::FleetFence(_)
        | SessionEvent::FleetHost(_)
        | SessionEvent::SessionStarted(_)
        | SessionEvent::SessionAwaitingInput(_)
        | SessionEvent::SessionResumed(_)
        | SessionEvent::SessionEnded(_)
        | SessionEvent::ProxyCredentialRotated(_)
        | SessionEvent::ProxyRateLimitAbsorbed(_)
        | SessionEvent::SpendWarning(_)
        | SessionEvent::BudgetCircuitBreakerTripped(_)
        | SessionEvent::BudgetOverrideApproved(_)
        | SessionEvent::BudgetConstraintExpired(_)
        | SessionEvent::DispatcherRestarted(_)
        | SessionEvent::AntiHaltingResumeConfirmed(_)
        | SessionEvent::SessionLeadershipMigrated(_)
        | SessionEvent::AgentQuestion(_)
        | SessionEvent::Participant(_)
        | SessionEvent::ContextInjection(_)
        | SessionEvent::LoginRequired(_)
        | SessionEvent::ApprovalRequired(_)
        | SessionEvent::LinkSpans(_)
        | SessionEvent::IdentifierSpans(_)
        | SessionEvent::SessionWaitingForRateLimitReset(_)
        | SessionEvent::SessionRateLimitWaitCompleted(_)
        | SessionEvent::SessionAccountSwitched(_)
        | SessionEvent::PriorityChanged(_)
        | SessionEvent::LlmTraffic(_)
        | SessionEvent::LlmTrafficCapReached(_)
        | SessionEvent::ProxySilence(_)
        | SessionEvent::ProxyOverloadHold(_)
        | SessionEvent::OverloadResume(_)
        | SessionEvent::InvestigationVerdict(_)
        | SessionEvent::SessionAwaitingInputKind(_)
        | SessionEvent::SessionActivityObservation(_)
        | SessionEvent::ProxyRateLimitAbsorbedReason(_)
        | SessionEvent::SessionResumedKind(_)
        | SessionEvent::SessionGitCommitAttributed(_)
        | SessionEvent::SessionPullRequestAttributed(_)
        | SessionEvent::SessionRepoInventorySample(_)
        | SessionEvent::SessionGitCommitPatchId(_)
        | SessionEvent::SessionGitCommitMessageDigest(_)
        | SessionEvent::SessionPullRequestMergeObserved(_)
        | SessionEvent::SessionPullRequestBaseBranch(_)
        | SessionEvent::LlmUsage(_)
        | SessionEvent::AgentSessionReport(_)
        | SessionEvent::LlmUsageTiming(_)
        | SessionEvent::RunnerReport(_)
        | SessionEvent::SessionAccountHandoff(_)
        | SessionEvent::SessionDeepResearchCompleted(_)
        | SessionEvent::AgentCacheReport(_)
        // The derived prevented-halts level (PHM-AREQ1), not a timeline item.
        | SessionEvent::PreventedHalts(_)
        // A command handed to a person and its return (ICH1 D0) are a wait
        // on a person, like the approval and login requests above; an
        // observed-session import has no kind for them.
        | SessionEvent::CommandHandedToPerson(_)
        | SessionEvent::CommandReturned(_)
        // A supervision record (§10.1) is the supervisor's, not the agent's.
        | SessionEvent::SessionSupervision(_) => None,
    }
}

fn bytes_to_string(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into())
}

fn parse_json_bytes_or_string(bytes: Vec<u8>) -> serde_json::Value {
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| serde_json::Value::String(bytes_to_string(bytes)))
}

fn ns_to_datetime(ts_ns: u64) -> DateTime<Utc> {
    let secs = (ts_ns / 1_000_000_000).min(i64::MAX as u64) as i64;
    let nanos = (ts_ns % 1_000_000_000) as u32;
    DateTime::<Utc>::from_timestamp(secs, nanos).unwrap_or_else(Utc::now)
}

/// Why [`read_native_session`] refused an input, for callers that classify
/// failures without reading their messages (`ah session-file audit` reports a
/// failure class, never a message, because messages name paths).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum NativeReadFailure {
    /// The path does not exist.
    NotFound,
    /// The path is a directory.
    IsDirectory,
    /// A JSONL format was handed a SQLite database (R2).
    SqliteNotJsonl,
    /// The first non-empty line is not a JSON object (R2).
    FirstLineNotJsonObject,
    /// More than half of the non-empty lines are not JSON objects (R2).
    MostlyNotJsonObjects,
    /// The parser produced no events (R2).
    NoEvents,
    /// More than half of the non-empty lines failed to parse (R2).
    MostlyUnparseable,
    /// The requested session is not in the SQLite store.
    SqliteSessionMissing,
}

impl NativeReadFailure {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not-found",
            Self::IsDirectory => "is-directory",
            Self::SqliteNotJsonl => "sqlite-not-jsonl",
            Self::FirstLineNotJsonObject => "first-line-not-json-object",
            Self::MostlyNotJsonObjects => "mostly-not-json-objects",
            Self::NoEvents => "no-events",
            Self::MostlyUnparseable => "mostly-unparseable",
            Self::SqliteSessionMissing => "sqlite-session-missing",
        }
    }
}

/// A refusal of [`read_native_session`]: its class, and the message the
/// command prints.
#[derive(Debug)]
pub(crate) struct NativeReadError {
    pub(crate) failure: NativeReadFailure,
    message: String,
}

impl std::fmt::Display for NativeReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NativeReadError {}

fn read_failure(failure: NativeReadFailure, message: String) -> anyhow::Error {
    anyhow::Error::new(NativeReadError { failure, message })
}

pub(crate) async fn read_native_session(
    path: &Path,
    options: NativeReadOptions<'_>,
) -> Result<NativeSessionRead> {
    if !path.exists() {
        return Err(read_failure(
            NativeReadFailure::NotFound,
            format!("session file does not exist: {}", path.display()),
        ));
    }
    if path.is_dir() {
        return Err(read_failure(
            NativeReadFailure::IsDirectory,
            format!(
                "expected one native session file, got directory {}; use `ah session-file list` \
                 first",
                path.display()
            ),
        ));
    }

    let (mut watcher, source_agent) = create_watcher(path, options.source_agent).await?;
    let is_sqlite_store = path.extension().is_some_and(|extension| extension == "db");
    // An OpenCode SQLite store: its `session` row is the source's identity
    // (R3, R4). Pin the parser to that session so the events and the identity
    // come from the same one, even if the store changes while it is read.
    let opencode_session = if source_agent == SessionFileAgent::Opencode && is_sqlite_store {
        let session = match options.sqlite_session_id {
            Some(id) => {
                let session =
                    OpenCodeSessionWatcher::sqlite_session_by_id(path, id).with_context(|| {
                        format!("failed to read the session table of {}", path.display())
                    })?;
                if session.is_none() {
                    return Err(read_failure(
                        NativeReadFailure::SqliteSessionMissing,
                        format!("{} holds no session {id}", path.display()),
                    ));
                }
                session
            }
            None => OpenCodeSessionWatcher::select_sqlite_session(path).with_context(|| {
                format!("failed to read the session table of {}", path.display())
            })?,
        };
        if let Some(session) = &session {
            watcher = Box::new(OpenCodeSessionWatcher::new_pinned(
                path.to_path_buf(),
                session.id.clone(),
            ));
        }
        session
    } else {
        None
    };
    // Goose's shared store: a requested session pins the parser to it;
    // otherwise the parser reads the most recently updated one.
    if source_agent == SessionFileAgent::Goose && is_sqlite_store {
        if let Some(id) = options.sqlite_session_id {
            watcher = Box::new(GooseSessionWatcher::new_pinned(
                path.to_path_buf(),
                id.to_string(),
            ));
        }
    }
    // The Cursor IDE's store holds many conversations, likewise. Unpinned,
    // the parser reads the most recently updated one that holds messages;
    // a store with none (only drafts) is refused here, saying so.
    if source_agent == SessionFileAgent::Cursor
        && CursorSourceKind::of_path(path) == Some(CursorSourceKind::IdeStore)
    {
        match options.sqlite_session_id {
            Some(id) => {
                watcher = Box::new(CursorSessionWatcher::new_pinned(
                    path.to_path_buf(),
                    id.to_string(),
                ));
            }
            None => {
                let composers =
                    CursorSessionWatcher::list_sqlite_sessions(path).with_context(|| {
                        format!("failed to list the conversations of {}", path.display())
                    })?;
                if composers.iter().all(|composer| composer.message_count == 0) {
                    return Err(read_failure(
                        NativeReadFailure::SqliteSessionMissing,
                        format!(
                            "{} holds no Cursor conversation with messages ({} empty or draft \
                             conversations)",
                            path.display(),
                            composers.len()
                        ),
                    ));
                }
            }
        }
    }
    // Zed's thread stores hold many threads, likewise: a requested thread
    // pins the parser to it; otherwise it reads the most recently updated
    // thread with messages, and a store with none is refused here.
    if source_agent == SessionFileAgent::Zed
        && ZedStoreFile::of_file(path).is_some_and(ZedStoreFile::holds_many_threads)
    {
        match options.sqlite_session_id {
            Some(id) => {
                watcher = Box::new(ZedSessionWatcher::new_pinned(
                    path.to_path_buf(),
                    id.to_string(),
                ));
            }
            None => {
                let threads = ZedSessionWatcher::list_sqlite_sessions(path)
                    .with_context(|| format!("failed to list the threads of {}", path.display()))?;
                if threads.iter().all(|thread| thread.message_count == 0) {
                    return Err(read_failure(
                        NativeReadFailure::SqliteSessionMissing,
                        format!(
                            "{} holds no Zed thread with messages ({} empty threads)",
                            path.display(),
                            threads.len()
                        ),
                    ));
                }
            }
        }
    }
    // R2: refuse input that is not what a JSONL parser expects before it runs.
    let scan = if reads_jsonl(source_agent, path) {
        Some(scan_jsonl_input(path, source_agent, options.agy_data_dirs)?)
    } else {
        None
    };
    // Count per-line failures instead of logging each one; the total is
    // reported once below.
    let failures = watcher.entry_parse_failures();
    if let Some(failures) = &failures {
        failures.set_quiet(true);
    }
    // A complete file, read once to its end: the result does not depend on
    // how fast the parser runs, and records it holds back are released.
    let events = read_complete_session_file(watcher.as_mut())
        .await
        .with_context(|| format!("failed to read session file {}", path.display()))?;

    let watcher_failures = failures.as_ref().map_or(0, |failures| failures.count() as usize);
    let rejected_offsets = failures.map(|failures| failures.offsets()).unwrap_or_default();
    let (non_empty_lines, skipped_lines) = match scan {
        Some(scan) => (
            Some(scan.non_empty_lines),
            scan.bad_lines.max(watcher_failures),
        ),
        None => (None, watcher_failures),
    };
    let calls_outside = calls_outside_the_file(source_agent, path, &events).await;
    let (
        mut timeline,
        UnpairedResults {
            orphans: orphan_tool_results,
            call_outside_file: results_with_call_outside_file,
        },
    ) = events_to_timeline_paired(source_agent, &events, &calls_outside);
    // R2: no conversation is a refusal, unless the records are the source
    // agent's own non-conversational ones: then it is a session with nothing
    // to convert (a Claude Code transcript of permission-mode and cost
    // records), which reads as an empty session.
    if timeline.events.is_empty()
        && !holds_recognized_records(&source_agent.to_agent_type(), &events)
    {
        let lines = non_empty_lines
            .map(|lines| format!("; {lines} non-empty lines, {skipped_lines} failed to parse"))
            .unwrap_or_default();
        return Err(read_failure(
            NativeReadFailure::NoEvents,
            format!(
                "parsed no events from {} as a {} session{lines}; is this the right file and \
                 --agent?",
                path.display(),
                source_agent.as_str()
            ),
        ));
    }
    if let Some(lines) = non_empty_lines {
        if more_than_half(skipped_lines, lines) {
            return Err(read_failure(
                NativeReadFailure::MostlyUnparseable,
                format!(
                    "{skipped_lines} of {lines} non-empty lines in {} failed to parse as {} \
                     session entries (more than half); refusing to use a mostly unparseable file",
                    path.display(),
                    source_agent.as_str()
                ),
            ));
        }
    }
    // R3/R4: what the source says about its own identity. For AntiGravity
    // that is the conversation database next to the transcript; for an
    // OpenCode store, the session row read above.
    let agent_type = source_agent.to_agent_type();
    let mut identity = SourceIdentity::from_session_events(&agent_type, path, &events);
    if let Some(session) = &opencode_session {
        identity = identity.with_opencode_session(path, session);
    }
    let mut agy_database = None;
    if source_agent == SessionFileAgent::AntiGravity {
        agy_database = options
            .agy_database
            .map(Path::to_path_buf)
            .or_else(|| agy_source::database_of_transcript(path))
            // A store read as the conversation is its own metadata source
            // (a `.pb` names its conversation and workspaces too).
            .or_else(|| AgyStoreKind::of_path(path).map(|_| path.to_path_buf()));
        if let Some(database) = &agy_database {
            identity = identity.with_agy_database(database);
        }
        // A database that records no workspace: `agy`'s prompt history may
        // (FSA2w; R4). The audit's provenance reads this same identity.
        identity = identity.with_agy_prompt_history(agy_database.as_deref().unwrap_or(path));
    }
    // A Windsurf Cascade names its conversation and workspaces as an
    // AntiGravity `.pb` does.
    if source_agent == SessionFileAgent::Windsurf {
        identity = identity.with_agy_database(path);
    }
    if let Some(id) = identity.metadata_session_id.as_ref().or(identity.path_session_id.as_ref()) {
        timeline.session.session_id = id.clone();
    }
    if let [cwd] = identity.metadata_cwds.as_slice() {
        timeline.session.cwd = cwd.clone();
    }
    Ok(NativeSessionRead {
        path: path.to_path_buf(),
        source_agent,
        events,
        timeline,
        skipped_lines,
        rejected_offsets,
        orphan_tool_results,
        results_with_call_outside_file,
        identity,
        agy_database,
        sqlite_session_id: options.sqlite_session_id.map(str::to_string),
    })
}

/// The source's still-active scheduled and background work (R7), without
/// dispositions. `None` (not checked) for a source agent without an
/// extractor, or when extraction fails; failures and fallbacks are warned
/// about on stderr.
fn read_live_state(session: &NativeSessionRead) -> Option<Vec<LiveStateItem>> {
    if session.source_agent != SessionFileAgent::AntiGravity {
        return None;
    }
    match agy_live_state::extract_agy_live_state(&session.path, session.agy_database.as_deref()) {
        Ok(extraction) => {
            for warning in &extraction.warnings {
                let _ = write_stderr_line(format!("warning: {warning}"));
            }
            Some(extraction.items)
        }
        Err(err) => {
            let _ = write_stderr_line(format!("warning: live state not checked: {err}"));
            None
        }
    }
}

#[cfg(test)]
impl NativeSessionRead {
    /// A read with the given parts, for the audit's record-accounting tests.
    pub(crate) fn for_audit_test(
        source_agent: SessionFileAgent,
        events: Vec<SessionFileEvent>,
        timeline: ObservedEventTimeline,
        orphan_tool_results: Vec<usize>,
        rejected_offsets: Vec<u64>,
        identity: SourceIdentity,
    ) -> Self {
        Self {
            path: PathBuf::new(),
            source_agent,
            events,
            timeline,
            skipped_lines: rejected_offsets.len(),
            rejected_offsets,
            orphan_tool_results,
            results_with_call_outside_file: Vec::new(),
            identity,
            agy_database: None,
            sqlite_session_id: None,
        }
    }
}

impl NativeSessionRead {
    /// The source's own session ID: its metadata, else its path rule.
    fn source_session_id(&self) -> Option<String> {
        self.identity
            .metadata_session_id
            .clone()
            .or_else(|| self.identity.path_session_id.clone())
    }
}

/// Report skipped lines once (R2), instead of one warning per line.
pub(crate) fn warn_skipped_lines(session: &NativeSessionRead) {
    if session.skipped_lines > 0 {
        let _ = write_stderr_line(format!(
            "warning: skipped {} line(s) of {} that failed to parse",
            session.skipped_lines,
            session.path.display()
        ));
    }
}

fn more_than_half(part: usize, whole: usize) -> bool {
    part.saturating_mul(2) > whole
}

/// The first bytes of every SQLite 3 database file
/// (<https://www.sqlite.org/fileformat.html#the_database_header>).
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Does this agent read `path` as JSONL? Formats whose native store really is
/// SQLite are exempt from sniffing: OpenCode always (its stores are SQLite or
/// single JSON documents), ZCode always (one `.zcode/cli/db/db.sqlite` per
/// home, read through `ah_agents::session_watchers::zcode`), and Goose's
/// current `sessions.db` (`specs/Native-Session-Migration.md` R2).
pub(crate) fn reads_jsonl(agent: SessionFileAgent, path: &Path) -> bool {
    match agent {
        SessionFileAgent::Opencode | SessionFileAgent::Zcode => false,
        SessionFileAgent::Goose => path.extension().is_none_or(|extension| extension != "db"),
        // A pre-0.4x session is one JSON document, read whole.
        SessionFileAgent::Gemini => !ah_agents::session_watchers::is_legacy_session_document(path),
        // A conversation with no transcript is read from its trajectory
        // store (`conversations/<id>.db` or `.pb`).
        SessionFileAgent::AntiGravity => AgyStoreKind::of_path(path).is_none(),
        // Only the agent transcripts are JSONL; the stores are SQLite.
        SessionFileAgent::Cursor => {
            CursorSourceKind::of_path(path).is_none_or(|kind| kind == CursorSourceKind::Transcript)
        }
        // A whole JSON document, or a log replayed whole
        // (`ah_agents::copilot_chat_session`); a sealed protobuf; a SQLite
        // or LMDB store, or a whole JSON text thread (`ah_agents::zed_session`).
        SessionFileAgent::CopilotChat | SessionFileAgent::Windsurf | SessionFileAgent::Zed => false,
        _ => true,
    }
}

/// Line counts from [`scan_jsonl_input`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JsonlScan {
    pub(crate) non_empty_lines: usize,
    /// Non-empty lines that are not a JSON object.
    pub(crate) bad_lines: usize,
}

/// Sniff a JSONL input before parsing it (R2): refuse a SQLite database, a
/// file whose first non-empty line is not a JSON object, and a file where
/// more than half of the non-empty lines are not JSON objects.
pub(crate) fn scan_jsonl_input(
    path: &Path,
    agent: SessionFileAgent,
    agy_data_dirs: &[PathBuf],
) -> Result<JsonlScan> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("failed to open session file {}", path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    let head = reader
        .fill_buf()
        .with_context(|| format!("failed to read session file {}", path.display()))?;
    if head.starts_with(SQLITE_HEADER) {
        return Err(read_failure(
            NativeReadFailure::SqliteNotJsonl,
            format!(
                "{} is a SQLite database, not a {} JSONL session file; refusing to parse it{}",
                path.display(),
                agent.as_str(),
                wrong_input_hint(path, agent, agy_data_dirs)
            ),
        ));
    }

    let mut scan = JsonlScan {
        non_empty_lines: 0,
        bad_lines: 0,
    };
    let mut line = Vec::new();
    let mut line_number = 0usize;
    let mut offset = 0u64;
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .with_context(|| format!("failed to read session file {}", path.display()))?;
        if read == 0 {
            break;
        }
        line_number += 1;
        let line_offset = offset;
        offset += read as u64;
        let text = String::from_utf8_lossy(&line);
        // As the parser reads it: a leading BOM is not part of the first line.
        let text = jsonl_record_text(&text, line_offset);
        if text.is_empty() {
            continue;
        }
        scan.non_empty_lines += 1;
        let is_object =
            serde_json::from_str::<serde_json::Value>(text).is_ok_and(|value| value.is_object());
        if !is_object {
            if scan.non_empty_lines == 1 {
                return Err(read_failure(
                    NativeReadFailure::FirstLineNotJsonObject,
                    format!(
                        "{} is not a {} JSONL session file: its first non-empty line (line \
                         {line_number}) is not a JSON object; refusing to parse it{}",
                        path.display(),
                        agent.as_str(),
                        wrong_input_hint(path, agent, agy_data_dirs)
                    ),
                ));
            }
            scan.bad_lines += 1;
        }
    }
    if more_than_half(scan.bad_lines, scan.non_empty_lines) {
        return Err(read_failure(
            NativeReadFailure::MostlyNotJsonObjects,
            format!(
                "{} of {} non-empty lines in {} are not JSON objects (more than half); it is \
                 not a {} JSONL session file{}",
                scan.bad_lines,
                scan.non_empty_lines,
                path.display(),
                agent.as_str(),
                wrong_input_hint(path, agent, agy_data_dirs)
            ),
        ));
    }
    Ok(scan)
}

/// For AntiGravity, name the transcript R1 resolves a misdirected input to,
/// searching the same roots as resolution (including `--agy-data-dir`).
fn wrong_input_hint(path: &Path, agent: SessionFileAgent, agy_data_dirs: &[PathBuf]) -> String {
    if agent != SessionFileAgent::AntiGravity {
        return String::new();
    }
    let id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| agy_source::is_conversation_id(stem));
    if let Some(id) = id {
        let roots = AgyDataRoots::for_current_user(agy_data_dirs);
        if let Ok(resolved) =
            agy_source::resolve_agy_source(Path::new(id), &roots, AgyResolveOptions::default())
        {
            return format!(
                ". Conversation {id} resolves to the transcript {}; pass it, or the bare ID",
                resolved.transcript.display()
            );
        }
    }
    format!(
        ". AntiGravity input is a transcript ({}), or a reference that resolves to one: a \
         conversation ID, conversations/<id>.db or brain/<id>/",
        agy_source::ACCEPTED_TRANSCRIPTS_HINT
    )
}

pub(crate) async fn create_watcher(
    path: &Path,
    source_agent: Option<SessionFileAgent>,
) -> Result<(Box<dyn SessionFileWatcher>, SessionFileAgent)> {
    if let Some(agent) = source_agent {
        let watcher: Box<dyn SessionFileWatcher> = match agent {
            SessionFileAgent::ClaudeCode => {
                Box::new(ClaudeCodeSessionWatcher::new(path.to_path_buf()))
            }
            SessionFileAgent::Codex => Box::new(CodexSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Goose => Box::new(GooseSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Opencode => Box::new(OpenCodeSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Grok => Box::new(GrokSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Gemini => Box::new(GeminiSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Qwen => Box::new(QwenSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Copilot => Box::new(CopilotSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::AntiGravity => {
                Box::new(AntiGravitySessionWatcher::new(path.to_path_buf()))
            }
            SessionFileAgent::Cursor => Box::new(CursorSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::CopilotChat => {
                Box::new(CopilotChatSessionWatcher::new(path.to_path_buf()))
            }
            SessionFileAgent::Windsurf => {
                Box::new(AntiGravitySessionWatcher::for_windsurf(path.to_path_buf()))
            }
            SessionFileAgent::Zed => Box::new(ZedSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Muse => Box::new(MuseSessionWatcher::new(path.to_path_buf())),
            SessionFileAgent::Zcode => Box::new(
                ah_agents::session_watchers::zcode_session_watcher(path.to_path_buf()),
            ),
            SessionFileAgent::MinimaxCode => Box::new(
                ah_agents::session_watchers::MinimaxCodeSessionWatcher::new(path.to_path_buf()),
            ),
        };
        return Ok((watcher, agent));
    }

    let (watcher, agent_type) = create_watcher_for_path(path).await.with_context(|| {
        format!(
            "could not infer native session format for {}",
            path.display()
        )
    })?;
    let agent = SessionFileAgent::from_agent_type(&agent_type).ok_or_else(|| {
        anyhow::anyhow!(
            "unsupported native session format for {}: {}",
            path.display(),
            agent_type.display_name()
        )
    })?;
    Ok((watcher, agent))
}

/// For each tool result of `events` whose call no event of the read holds,
/// and whose source names the record that held the call although the file
/// at `path` holds no such record: the result's index in `events` and the
/// record's ID.
///
/// Only Claude Code names that record (`sourceToolAssistantUUID`,
/// [`ClaudeCodeSessionWatcher::call_record_uuid`]). The m4 audit of
/// 2026-10-23 found six such results in sub-agent transcripts, 2.1.170 and
/// 2.1.220: the named record is in neither the sub-agent's file, its
/// siblings, nor the parent session's file. Claude Code removes the
/// messages of a streaming attempt it abandons from the file (`tombstone`,
/// `removeMessageByUuid`), and the result of a call whose tool had already
/// started is written after that. A sub-agent or forked transcript can also
/// open with the result of a call its parent session made. Either way the
/// file cannot hold the call, and says so (`docs/research/Claude-Session-File-Format.md`,
/// "Tool results and their calls"). The file is read again for its
/// records' IDs only when a result has no call, and a file that cannot be
/// read again yields no claim, so such a result stays an orphan.
async fn calls_outside_the_file(
    source_agent: SessionFileAgent,
    path: &Path,
    events: &[SessionFileEvent],
) -> HashMap<usize, String> {
    if source_agent != SessionFileAgent::ClaudeCode {
        return HashMap::new();
    }
    let call_ids: HashSet<&str> = events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::ToolUse {
                tool_id: Some(id), ..
            } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let candidates: Vec<(usize, String)> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            matches!(&event.entry_type, SessionEntryType::ToolResult { tool_id, .. }
                if !call_ids.contains(tool_id.as_str()))
        })
        .filter_map(|(index, event)| {
            let record: serde_json::Value =
                serde_json::from_str(event.raw_json.as_deref()?).ok()?;
            let call_record = ClaudeCodeSessionWatcher::call_record_uuid(&record)?;
            Some((index, call_record.to_string()))
        })
        .collect();
    if candidates.is_empty() {
        return HashMap::new();
    }
    match ClaudeCodeSessionWatcher::transcript_record_uuids(path).await {
        Ok(uuids) => candidates
            .into_iter()
            .filter(|(_, call_record)| !uuids.contains(call_record))
            .collect(),
        Err(error) => {
            let _ = write_stderr_line(format!(
                "warning: could not re-read {} for the records of its tool calls: {error}",
                path.display()
            ));
            HashMap::new()
        }
    }
}

/// The tool results of a read that completed no call
/// ([`events_to_timeline_paired`]), as indices into its events.
#[derive(Debug, Default)]
struct UnpairedResults {
    /// Results whose call is in no event of the read, and whose source does
    /// not say where it is.
    orphans: Vec<usize>,
    /// Results whose call is outside the file, in the record the source
    /// names ([`calls_outside_the_file`]).
    call_outside_file: Vec<usize>,
}

/// [`events_to_timeline_paired`] for a read whose source says nothing of
/// where the calls of its unpaired results are: the timeline, and the
/// indices of those results.
#[cfg(test)]
fn events_to_timeline_with_orphans(
    source_agent: SessionFileAgent,
    events: &[SessionFileEvent],
) -> (ObservedEventTimeline, Vec<usize>) {
    let (timeline, unpaired) = events_to_timeline_paired(source_agent, events, &HashMap::new());
    (timeline, unpaired.orphans)
}

/// The observed timeline of parsed session entries.
///
/// Its session ID and cwd start empty and are filled from `SessionHeader`
/// entries; [`read_native_session`] then applies the source identity. The
/// process working directory is never used (R4, trap T5), and the file stem
/// is never the session ID (R3, trap T4).
///
/// Also returned: the tool results whose call is not among `events` at all
/// (a Claude Code sub-agent or forked transcript opens with the result of a
/// call its parent session made). Each is kept as a tool result without its
/// call ([`ObservedEventKind::tool_result_without_call`]), so its output
/// still reaches the AHR. A result `calls_outside` names (by its index in
/// `events`) also says that its call is outside the file, in the record
/// named ([`ObservedEventKind::with_call_outside_this_file`]); the others
/// are orphans. `ah session-file audit` reports the two apart, as
/// `result-call-outside-file` and `orphan-tool-result`.
fn events_to_timeline_paired(
    source_agent: SessionFileAgent,
    events: &[SessionFileEvent],
    calls_outside: &HashMap<usize, String>,
) -> (ObservedEventTimeline, UnpairedResults) {
    let mut metadata = SessionMetadata::new(String::new(), PathBuf::new());
    for event in events {
        if let Some(ObservedEventKind::SessionInfo {
            session_id,
            cwd,
            metadata: agent_metadata,
        }) = event.entry_type.to_observed_event_kind()
        {
            if !session_id.is_empty() {
                metadata.session_id = session_id;
            }
            if !cwd.is_empty() {
                metadata.cwd = PathBuf::from(cwd);
            }
            if let Some(model) = agent_metadata.get("model").and_then(|value| value.as_str()) {
                metadata.model = Some(model.to_string());
            }
            if let Some(provider) = agent_metadata.get("provider").and_then(|value| value.as_str())
            {
                metadata.provider = Some(provider.to_string());
            }
        }
    }

    let mut timeline = ObservedEventTimeline::new(source_agent.to_agent_type(), metadata);
    // A tool result completes the `ToolExecution` its call produced; it is not
    // an event of its own (`SessionEntryType::to_observed_event_kind`).
    // Without this pairing a conversion drops every tool output.
    // A Windsurf Cascade is an AntiGravity trajectory and pairs the same way.
    let mut pending_calls = ToolCallPairing::new(
        events,
        matches!(
            source_agent,
            SessionFileAgent::AntiGravity | SessionFileAgent::Windsurf
        ),
    );
    let mut unpaired = UnpairedResults::default();
    for (event_index, event) in events.iter().enumerate() {
        if let SessionEntryType::ToolResult {
            tool_id,
            content,
            is_error,
        } = &event.entry_type
        {
            let result = if *is_error {
                ToolResult::error(content.clone())
            } else {
                ToolResult::success(content.clone())
            };
            match pending_calls.complete(tool_id, result) {
                Completion::Paired(index, result) => {
                    if let Some(ObservedEventKind::ToolExecution { result: slot, .. }) =
                        timeline.events.get_mut(index).map(|event| &mut event.kind)
                    {
                        *slot = result;
                    }
                }
                Completion::Deferred => {}
                Completion::Unpaired(result) => {
                    // Keep the output where the result stands, with the
                    // call's ID. When a call of this read has the ID, the
                    // result is a further output of that call (it already
                    // took one), named after it; otherwise the call is in no
                    // file this read holds: outside the file, where the
                    // source names its record, else the result is an orphan.
                    let mut call_record = None;
                    let tool_name = match pending_calls.converted_call_name(tool_id) {
                        Some(name) => name.to_string(),
                        None => {
                            call_record = calls_outside.get(&event_index);
                            if call_record.is_some() {
                                unpaired.call_outside_file.push(event_index);
                            } else {
                                unpaired.orphans.push(event_index);
                            }
                            ah_core::UNNAMED_TOOL.to_string()
                        }
                    };
                    let mut kind = ObservedEventKind::tool_result_without_call(
                        tool_name,
                        tool_id.clone(),
                        result,
                    );
                    if let Some(call_record) = call_record {
                        kind = kind.with_call_outside_this_file(call_record.clone());
                    }
                    timeline.push_event(ObservedEvent::with_timestamps(
                        event.event_id.clone(),
                        kind,
                        event.detected_at,
                        None,
                        event.file_offset,
                    ));
                }
            }
            continue;
        }
        let Some(mut kind) = event.entry_type.to_observed_event_kind() else {
            continue;
        };
        if let SessionEntryType::ToolUse { tool_id, .. } = &event.entry_type {
            // A result that came before its call completes it at once.
            if let Some(early) = pending_calls.call(tool_id.clone(), timeline.events.len()) {
                if let ObservedEventKind::ToolExecution { result, .. } = &mut kind {
                    *result = early;
                }
            }
        }
        timeline.push_event(ObservedEvent::with_timestamps(
            event.event_id.clone(),
            kind,
            event.detected_at,
            None,
            event.file_offset,
        ));
    }
    (timeline, unpaired)
}

/// What [`ToolCallPairing::complete`] did with a result.
#[derive(Debug)]
enum Completion {
    /// It completes the call at this timeline index.
    Paired(usize, ToolResult),
    /// Its call comes later; the call takes it when it arrives.
    Deferred,
    /// No call is waiting for it: no call in the events has its ID (the
    /// call is in another file), or every call with its ID already took a
    /// result (a further output of that call).
    Unpaired(ToolResult),
}

/// Pairs tool results with the timeline index of the call they complete.
///
/// A result pairs with the pending call that has its tool ID. A result can
/// come before its call: Claude Code's causal gate restores order only along
/// `parentUuid`, and a result need not hang from the record that carries its
/// call, and a live gate releases a call whose parent is in another file only
/// after its hold limit. Such a result waits for the call with its ID that
/// comes later in the events, and the call takes it on arrival. A result
/// whose ID no call in the events has is unpaired: its call is in another
/// file.
///
/// AntiGravity has no native call IDs; its watcher synthesizes positional
/// ones (`agy:<step_index>:<ordinal>`, where a result points at the step
/// before it), which do not match for the second call of a multi-call step.
/// With `positional_fallback` such a result pairs with the oldest pending
/// call of the latest step that made calls, the order `agy` writes results
/// in.
#[derive(Debug, Default)]
struct ToolCallPairing {
    /// `(tool ID, timeline index)` of calls without a result yet, in order.
    pending: Vec<(Option<String>, usize)>,
    /// How many calls with each ID the events still hold ahead of the
    /// current position.
    calls_ahead: HashMap<String, usize>,
    /// Results that came before their call, in arrival order, by call ID.
    early_results: HashMap<String, VecDeque<ToolResult>>,
    /// The tool name of every call in the events, by call ID (the first
    /// call's name when an ID repeats). A result that finds no call to
    /// complete but whose ID is here is a further output of a call that
    /// converted, not an orphan. Empty for `positional_fallback`, whose
    /// synthesized IDs repeat across different calls.
    call_names: HashMap<String, String>,
    positional_fallback: bool,
}

impl ToolCallPairing {
    /// A pairing for `events`, which it scans for the IDs of their calls.
    ///
    /// With `positional_fallback` no result waits for a later call: an
    /// AntiGravity result always follows its step's calls, and its
    /// synthesized IDs repeat (`agy:unknown:<ordinal>` for steps without an
    /// index), so a later call with the same ID is a different call.
    ///
    /// Nor does a result with an empty ID: a reader gives a call and its
    /// result `""` when the source names neither (a Gemini or Qwen call
    /// without an `id`), and every such call would share it, so a later one
    /// is not the call an early result belongs to.
    fn new(events: &[SessionFileEvent], positional_fallback: bool) -> Self {
        let mut calls_ahead: HashMap<String, usize> = HashMap::new();
        let mut call_names: HashMap<String, String> = HashMap::new();
        for event in events.iter().filter(|_| !positional_fallback) {
            if let SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(id),
                ..
            } = &event.entry_type
            {
                if id.is_empty() {
                    continue;
                }
                *calls_ahead.entry(id.clone()).or_default() += 1;
                call_names.entry(id.clone()).or_insert_with(|| tool_name.clone());
            }
        }
        Self {
            calls_ahead,
            call_names,
            positional_fallback,
            ..Self::default()
        }
    }

    /// The tool name of the call with ID `tool_id`, when one of the events
    /// is that call. A result the pairing leaves unpaired although its call
    /// is here is a further output of that call: Codex's code mode writes
    /// each later output of a running `exec` cell (its `notify`) as one
    /// more result with the cell's call ID, and Claude Code 2.1 re-appends
    /// a result record it already wrote, or writes a second result for a
    /// call whose first one failed.
    fn converted_call_name(&self, tool_id: &str) -> Option<&str> {
        self.call_names.get(tool_id).map(String::as_str)
    }

    /// Register a call at timeline index `index`. Returns the result it takes
    /// at once when its result came first; otherwise the call waits for it.
    fn call(&mut self, tool_id: Option<String>, index: usize) -> Option<ToolResult> {
        if let Some(id) = &tool_id {
            if let Some(ahead) = self.calls_ahead.get_mut(id) {
                *ahead = ahead.saturating_sub(1);
            }
            if let Some(early) = self.early_results.get_mut(id).and_then(VecDeque::pop_front) {
                return Some(early);
            }
        }
        self.pending.push((tool_id, index));
        None
    }

    /// Pair `result` with the call `tool_id` names: a pending one, else one
    /// still ahead, else (AntiGravity) by position; otherwise it is unpaired.
    fn complete(&mut self, tool_id: &str, result: ToolResult) -> Completion {
        if let Some(position) =
            self.pending.iter().position(|(id, _)| id.as_deref() == Some(tool_id))
        {
            return Completion::Paired(self.pending.remove(position).1, result);
        }
        // Only as many results wait as there are calls ahead to take them, so
        // a duplicate result never strands a later call's own result.
        let ahead = self.calls_ahead.get(tool_id).copied().unwrap_or(0);
        let waiting = self.early_results.get(tool_id).map_or(0, VecDeque::len);
        if waiting < ahead {
            self.early_results.entry(tool_id.to_string()).or_default().push_back(result);
            return Completion::Deferred;
        }
        if let Some(position) =
            self.positional_fallback.then(|| self.oldest_of_latest_step()).flatten()
        {
            return Completion::Paired(self.pending.remove(position).1, result);
        }
        Completion::Unpaired(result)
    }

    /// The oldest pending call of the step that made the most recent pending
    /// call. Results follow their step's calls, so a call left without a
    /// result by an earlier step (a command still running, say) never takes
    /// a later step's result.
    fn oldest_of_latest_step(&self) -> Option<usize> {
        let step_of = |id: &Option<String>| {
            id.as_deref()
                .and_then(|id| id.rsplit_once(':'))
                .map(|(step, _)| step.to_string())
        };
        let latest = step_of(&self.pending.last()?.0);
        self.pending.iter().position(|(id, _)| step_of(id) == latest)
    }
}

/// What a directory reference means to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputScope {
    /// The caller needs exactly one file (`inspect`); a directory that is not
    /// an AntiGravity `brain/<id>` is an error.
    OneFile,
    /// The caller accepts many files (`list`, `convert`); a directory is
    /// searched recursively.
    DiscoverDirectories,
}

/// Resolve a source reference to the inputs to parse (R1).
///
/// An AntiGravity reference (explicit with `agent`, or recognizable by shape
/// when `agent` is `None`) resolves to the conversation's
/// `transcript_full.jsonl`, falling back to the lossy `transcript.jsonl`
/// ([`ResolvedSessionInput::lossy_fallback`]) unless `--require-full`. A
/// file is used as given. A directory is searched under
/// [`InputScope::DiscoverDirectories`]; the result may be empty, and
/// [`no_session_files_error`] phrases that case.
pub fn resolve_session_inputs(
    input: &Path,
    agent: Option<SessionFileAgent>,
    source: &SessionSourceArgs,
    scope: InputScope,
) -> Result<Vec<ResolvedSessionInput>> {
    let roots = LazyAgyRoots::new(&source.agy_data_dirs);
    let agy_reference = match agent {
        Some(SessionFileAgent::AntiGravity) => true,
        Some(_) => false,
        None => agy_source::looks_like_agy_reference(input),
    };
    if agy_reference {
        match agy_source::resolve_agy_source(input, roots.get(), source.agy_options()) {
            Ok(resolved) => {
                return Ok(vec![ResolvedSessionInput {
                    path: resolved.transcript,
                    agent: Some(SessionFileAgent::AntiGravity),
                    lossy_fallback: resolved.lossy,
                    agy_database: resolved.database,
                }]);
            }
            // Not a reference shape: an ordinary file or a directory to
            // search, handled below like any other agent's input.
            Err(AgySourceError::NotAReference(_)) if input.exists() => {}
            Err(error) => return Err(error.into()),
        }
    }

    if !input.exists() {
        bail!("session file does not exist: {}", input.display());
    }
    if input.is_file() {
        let agent =
            agent.or_else(|| SessionFileAgent::from_agent_type(&infer_agent_type_from_path(input)));
        return Ok(vec![ResolvedSessionInput {
            path: input.to_path_buf(),
            agent,
            lossy_fallback: None,
            agy_database: None,
        }]);
    }
    if scope == InputScope::OneFile {
        bail!(
            "expected one native session file, got directory {}; use `ah session-file list` first",
            input.display()
        );
    }
    let discovered = discover_session_files_with(
        input,
        agent,
        &roots,
        source.agy_options(),
        Some(MAX_DISCOVERY_FILES),
    )?;
    // A VS Code chat session's flat file beside its log, or a transferred
    // copy, is listed once (the audit plans the same rule itself, so that it
    // can count the copies it leaves out).
    let (discovered, _) = keep_one_copy_of_each_session(
        discovered,
        SessionFileAgent::CopilotChat,
        ah_agents::copilot_chat_session::paths::keep_one_copy_per_session,
    );
    Ok(drop_shadowed_opencode_json_sessions(discovered)
        .into_iter()
        .map(ResolvedSessionInput::from)
        .collect())
}

/// `discovered` without the OpenCode JSON session files whose session is
/// read from another file found with them: usually the store row that
/// OpenCode's JSON-to-SQLite migration copied it into, or whichever copy
/// [`OpenCodeSessionIndex`] chooses (the same choice the audit and the
/// import make). Store files are kept: a store holds other sessions
/// too. Discovery that finds no legacy JSON session file returns
/// `discovered` without reading any store.
pub(crate) fn drop_shadowed_opencode_json_sessions(
    discovered: Vec<DiscoveredSessionFile>,
) -> Vec<DiscoveredSessionFile> {
    let opencode = |file: &&DiscoveredSessionFile| file.agent == SessionFileAgent::Opencode;
    if !discovered
        .iter()
        .filter(opencode)
        .any(|file| json_session_storage_dir(&file.path).is_some())
    {
        return discovered;
    }
    let index = OpenCodeSessionIndex::build(
        discovered.iter().filter(opencode).map(|file| file.path.clone()),
    );
    let shadowed = index.shadowed_json_files();
    discovered
        .iter()
        .filter(|file| {
            !(file.agent == SessionFileAgent::Opencode && shadowed.contains(file.path.as_path()))
        })
        .cloned()
        .collect()
}

/// The error for a directory that holds no file the agent's discovery
/// accepts; it names the accepted file names (R1, trap T7).
pub fn no_session_files_error(input: &Path, agent: Option<SessionFileAgent>) -> anyhow::Error {
    match agent {
        Some(agent) => anyhow::anyhow!(
            "no {} session files found under {}: {}",
            agent.as_str(),
            input.display(),
            agent.accepted_session_files()
        ),
        None => anyhow::anyhow!(
            "no supported native session files found under {}; pass --from <agent> to see which \
             file names that agent accepts",
            input.display()
        ),
    }
}

/// AntiGravity data roots, computed on first use: computing them scans the
/// process table for running `agy` processes.
pub(crate) struct LazyAgyRoots<'a> {
    flag_roots: &'a [PathBuf],
    roots: OnceCell<AgyDataRoots>,
}

impl<'a> LazyAgyRoots<'a> {
    pub(crate) fn new(flag_roots: &'a [PathBuf]) -> Self {
        Self {
            flag_roots,
            roots: OnceCell::new(),
        }
    }

    pub(crate) fn get(&self) -> &AgyDataRoots {
        self.roots.get_or_init(|| AgyDataRoots::for_current_user(self.flag_roots))
    }
}

#[cfg(test)]
fn discover_session_files(
    path: &Path,
    source_agent: Option<SessionFileAgent>,
) -> Result<Vec<DiscoveredSessionFile>> {
    discover_session_files_with(
        path,
        source_agent,
        &LazyAgyRoots::new(&[]),
        AgyResolveOptions::default(),
        Some(MAX_DISCOVERY_FILES),
    )
}

/// Search `path` recursively for native session files.
///
/// Symlinks are skipped, except a symlink to a directory inside a known
/// AntiGravity data root: `agy --app_data_dir=antigravity` leaves
/// `antigravity-cli/brain/<id>` as such a link. Each directory is walked once
/// (by its resolved path), and each conversation is reported once: an
/// AntiGravity conversation under its preferred transcript
/// (`transcript_full.jsonl`, else the lossy `transcript.jsonl`), with symlinks
/// resolved.
///
/// `max_files` bounds how many files are examined: an interactive command
/// fails rather than walk a mistyped `/`, while a store-wide reader
/// (`ah session-file audit`) passes `None`.
pub(crate) fn discover_session_files_with(
    path: &Path,
    source_agent: Option<SessionFileAgent>,
    roots: &LazyAgyRoots<'_>,
    agy_options: AgyResolveOptions,
    max_files: Option<usize>,
) -> Result<Vec<DiscoveredSessionFile>> {
    let classify = |file: &Path| -> Option<SessionFileAgent> {
        // A store file that is no session (Claude Code's workflow journal,
        // whose name and extension are otherwise a transcript's) is never
        // one, whichever agent is asked for (Federated-Session-Search.md §4).
        if non_session_store_file(file).is_some() {
            return None;
        }
        let inferred = SessionFileAgent::from_agent_type(&infer_agent_type_from_path(file));
        match source_agent {
            // `--agent` restricts discovery to that agent's files.
            Some(agent) => (looks_like_session_file_for_agent(file, agent)
                || inferred == Some(agent))
            .then_some(agent),
            None => inferred,
        }
    };

    if path.is_file() {
        let discovered =
            source_agent.or_else(|| classify(path)).map(|agent| DiscoveredSessionFile {
                path: path.to_path_buf(),
                agent,
                lossy_fallback: None,
            });
        return Ok(discovered.into_iter().collect());
    }
    if !path.is_dir() {
        bail!("path is neither file nor directory: {}", path.display());
    }

    // Keyed by resolved path, so a conversation reached through a followed
    // symlink is not reported twice.
    let mut discovered: BTreeMap<PathBuf, DiscoveredSessionFile> = BTreeMap::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::from([canonical_or_self(path)]);
    let mut stack = vec![path.to_path_buf()];
    let mut visited_files = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)
            .with_context(|| format!("failed to read directory {}", dir.display()))?
        {
            let entry = entry?;
            let entry_path = entry.path();
            let file_type = entry.file_type()?;
            let is_dir = if file_type.is_symlink() {
                // Follow only directory links into a known data root.
                if !(entry_path.is_dir() && roots.get().contains(&entry_path)) {
                    continue;
                }
                true
            } else {
                file_type.is_dir()
            };
            if is_dir {
                if should_skip_discovery_dir(&entry_path) {
                    continue;
                }
                if visited_dirs.insert(canonical_or_self(&entry_path)) {
                    stack.push(entry_path);
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            visited_files += 1;
            if let Some(max_files) = max_files.filter(|max_files| visited_files > *max_files) {
                bail!(
                    "session-file discovery under {} examined more than {} files; narrow the path",
                    path.display(),
                    max_files
                );
            }
            let Some(agent) = classify(&entry_path) else {
                continue;
            };
            if agent == SessionFileAgent::AntiGravity
                && agy_source::is_conversation_store_path(&entry_path)
            {
                // A trajectory store: the copy of its conversation that its
                // data root keeps (the same file the brain/ walk reports),
                // else the store itself.
                let found = agy_source::conversation_source_of_store(&entry_path)
                    .map(|found| (found.transcript, found.lossy))
                    .unwrap_or_else(|| (canonical_or_self(&entry_path), None));
                discovered.entry(found.0.clone()).or_insert(DiscoveredSessionFile {
                    path: found.0,
                    agent,
                    lossy_fallback: found.1,
                });
                continue;
            }
            if agent == SessionFileAgent::AntiGravity {
                let logs_dir = entry_path.parent().unwrap_or(Path::new("."));
                // The transcript, or the conversation's store when that is
                // more complete (`AgyCopyCompleteness`).
                if let Some(found) =
                    agy_source::conversation_source_in_logs_dir(logs_dir, agy_options)?
                {
                    discovered.entry(found.transcript.clone()).or_insert(DiscoveredSessionFile {
                        path: found.transcript,
                        agent,
                        lossy_fallback: found.lossy,
                    });
                }
                continue;
            }
            discovered
                .entry(canonical_or_self(&entry_path))
                .or_insert(DiscoveredSessionFile {
                    path: entry_path,
                    agent,
                    lossy_fallback: None,
                });
        }
    }
    let mut discovered = discovered.into_values().collect::<Vec<_>>();
    discovered.sort_by(|a, b| a.path.cmp(&b.path));
    let discovered = keep_one_copy_per_agy_conversation(discovered).0;
    Ok(keep_one_copy_per_cursor_conversation(discovered).0)
}

/// `discovered` with one file per Cursor conversation, and how many other
/// copies were dropped: an agent transcript yields to a readable CLI store of
/// its conversation (or of its parent conversation, for a sub-agent's
/// transcript), which holds everything the transcript does and more
/// ([`ah_agents::cursor_session::keep_one_copy_per_conversation`]). Files of
/// other agents are kept as they are.
pub(crate) fn keep_one_copy_per_cursor_conversation(
    discovered: Vec<DiscoveredSessionFile>,
) -> (Vec<DiscoveredSessionFile>, u64) {
    keep_one_copy_of_each_session(
        discovered,
        SessionFileAgent::Cursor,
        ah_agents::cursor_session::keep_one_copy_per_conversation,
    )
}

/// `discovered` with the files of `agent` narrowed by `keep` (an agent's
/// one-copy-per-session rule, given that agent's paths, returning the paths
/// kept and how many it dropped), and that count. Files of other agents are
/// kept as they are, in order.
pub(crate) fn keep_one_copy_of_each_session(
    discovered: Vec<DiscoveredSessionFile>,
    agent: SessionFileAgent,
    keep: impl FnOnce(Vec<PathBuf>) -> (Vec<PathBuf>, u64),
) -> (Vec<DiscoveredSessionFile>, u64) {
    let paths: Vec<PathBuf> = discovered
        .iter()
        .filter(|file| file.agent == agent)
        .map(|file| file.path.clone())
        .collect();
    if paths.is_empty() {
        return (discovered, 0);
    }
    let (kept, dropped) = keep(paths);
    let kept: HashSet<PathBuf> = kept.into_iter().collect();
    let files = discovered
        .into_iter()
        .filter(|file| file.agent != agent || kept.contains(&file.path))
        .collect();
    (files, dropped)
}

/// `discovered` with one file per AntiGravity conversation, and how many
/// other copies were dropped.
///
/// One conversation can be found more than once: as a transcript and as
/// its trajectory store, and in several data roots (the Antigravity app's
/// `antigravity`, the IDE's `antigravity-ide` and the IDE's demo-mode
/// `antigravity-backup` hold copies of the same conversations). The copy
/// kept has the smallest [`agy_source::AgyCopyRank`], the rule the
/// resolver applies too: the most complete (`transcript_full.jsonl`, then
/// `conversations/<id>.db`, then the IDE's `conversations/<id>.pb`, then the
/// lossy `transcript.jsonl`), a copy outside the demo-mode backup, the most
/// recently modified, and the first path. Files of other agents, and
/// AntiGravity files whose conversation the path does not name, are kept as
/// they are.
pub(crate) fn keep_one_copy_per_agy_conversation(
    discovered: Vec<DiscoveredSessionFile>,
) -> (Vec<DiscoveredSessionFile>, u64) {
    // A file that is neither a transcript nor a store ranks after every copy.
    let rank = |file: &DiscoveredSessionFile| {
        let rank = agy_source::AgyCopyRank::of_path(&file.path);
        (rank.is_none(), rank)
    };
    let mut best: HashMap<String, usize> = HashMap::new();
    for (index, file) in discovered.iter().enumerate() {
        if file.agent != SessionFileAgent::AntiGravity {
            continue;
        }
        let Some(id) = agy_source::conversation_id_from_path(&file.path) else {
            continue;
        };
        match best.get(&id) {
            Some(&kept) if rank(&discovered[kept]) <= rank(file) => {}
            _ => {
                best.insert(id, index);
            }
        }
    }
    let kept: HashSet<usize> = best.values().copied().collect();
    let mut dropped = 0;
    let files = discovered
        .into_iter()
        .enumerate()
        .filter(|(index, file)| {
            let keep = file.agent != SessionFileAgent::AntiGravity
                || agy_source::conversation_id_from_path(&file.path).is_none()
                || kept.contains(index);
            dropped += u64::from(!keep);
            keep
        })
        .map(|(_, file)| file)
        .collect();
    (files, dropped)
}

/// `path` with symlinks resolved, else `path` as given.
///
/// `dunce::canonicalize`, as the AntiGravity resolver in `ah-agents`
/// (`agy_session::source`) canonicalizes: on Windows `std::fs::canonicalize`
/// returns the `\\?\C:\…` verbatim spelling, so the two halves of discovery
/// would key and report one file under two spellings, and a store reported
/// as itself would reach the operator as a `\\?\` path. Elsewhere the two are
/// identical (<https://docs.rs/dunce>).
fn canonical_or_self(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn should_skip_discovery_dir(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(".git" | "target" | "node_modules" | ".direnv" | ".venv")
    )
}

fn looks_like_session_file_for_agent(path: &Path, agent: SessionFileAgent) -> bool {
    let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
    match agent {
        SessionFileAgent::ClaudeCode => extension == "jsonl",
        SessionFileAgent::Goose => {
            extension == "jsonl" || file_name == ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE
        }
        SessionFileAgent::Codex => {
            file_name.ends_with(".rollout.jsonl")
                || (file_name.starts_with("rollout-") && extension == "jsonl")
        }
        // Any store, and a JSON session file, but not the message, part,
        // project, … files of OpenCode's legacy JSON storage, which are no
        // sessions of their own.
        SessionFileAgent::Opencode => {
            extension == "db"
                || (extension == "json"
                    && (json_session_storage_dir(path).is_some()
                        || !is_inside_opencode_json_storage(path)))
        }
        SessionFileAgent::Grok => file_name == "chat_history.jsonl",
        // `session-*.jsonl`, and the whole-document `session-*.json` that
        // Gemini CLI wrote before 0.4x (`specs/3rd-Party-Agents/Gemini-CLI.md`,
        // "Session store layout").
        SessionFileAgent::Gemini => {
            file_name.starts_with("session-") && (extension == "jsonl" || extension == "json")
        }
        // Qwen names its session file `<sessionId>.jsonl` (a UUID); accept any
        // `.jsonl` under a qwen chats dir. See QwenSessionWriter STEP-0 notes.
        SessionFileAgent::Qwen => extension == "jsonl",
        SessionFileAgent::Copilot => file_name == "events.jsonl",
        SessionFileAgent::AntiGravity => {
            agy_source::is_transcript_file_name(file_name)
                || agy_source::is_conversation_store_path(path)
        }
        SessionFileAgent::Cursor => CursorSourceKind::of_path(path).is_some(),
        SessionFileAgent::CopilotChat => CopilotChatSourceKind::of_path(path).is_some(),
        SessionFileAgent::Windsurf => ah_agents::windsurf_session::is_cascade_path(path),
        // `threads.db`, the legacy LMDB `data.mdb` and text threads; not the
        // abandoned bincode store (`threads-db.0.mdb`), which the audit's
        // census counts.
        SessionFileAgent::Zed => {
            ZedStoreFile::of_path(path).is_some_and(ZedStoreFile::is_session_source)
        }
        SessionFileAgent::Muse => file_name == "session.jsonl",
        SessionFileAgent::Zcode => {
            ah_agents::session_watchers::is_zcode_session_store(&path.to_string_lossy())
        }
        SessionFileAgent::MinimaxCode => {
            ah_agents::session_watchers::is_minimax_code_session_log(&path.to_string_lossy())
        }
    }
}

/// Whether `path` is a file of OpenCode's legacy JSON storage
/// (`storage/<kind>/<file>.json` or `storage/<kind>/<id>/<file>.json`,
/// `kind` being `message`, `part`, `project`, `session_diff`, `todo`, …).
fn is_inside_opencode_json_storage(path: &Path) -> bool {
    path.ancestors()
        .skip(2)
        .take(2)
        .any(|ancestor| ancestor.file_name().is_some_and(|name| name == "storage"))
}

/// The writer for `agent`, stamping `target_version` where the format
/// carries a version ([`resolve_target_version`]).
pub(crate) fn writer_for_agent(
    agent: SessionFileAgent,
    target_version: Option<&TargetVersion>,
) -> Result<Box<dyn AgentSessionWriter>> {
    let version = target_version.map(|version| version.version.clone());
    let writer: Box<dyn AgentSessionWriter> = match agent {
        SessionFileAgent::ClaudeCode => {
            // There is no placeholder: resolve_target_version either found
            // the installed version or failed naming --target-version.
            let Some(version) = version else {
                bail!("no Claude Code version to stamp; pass --target-version <version>")
            };
            Box::new(ClaudeCodeSessionWriter::new(version))
        }
        SessionFileAgent::Codex => {
            // Likewise: the installed `codex --version` or --target-version.
            let Some(version) = version else {
                bail!("no Codex version to stamp; pass --target-version <version>")
            };
            Box::new(CodexSessionWriter::new(version))
        }
        SessionFileAgent::Goose => Box::new(GooseSessionWriter::new()),
        SessionFileAgent::Opencode => Box::new(OpenCodeSessionWriter::new()),
        SessionFileAgent::Grok => Box::new(GrokSessionWriter::new()),
        SessionFileAgent::Gemini => Box::new(GeminiSessionWriter::new()),
        SessionFileAgent::Qwen => Box::new(QwenSessionWriter::new()),
        SessionFileAgent::Copilot => {
            bail!(
                "Copilot events.jsonl is a read-only native format; converting or exporting to Copilot is not supported"
            )
        }
        SessionFileAgent::AntiGravity => Box::new(AntiGravitySessionWriter::new()),
        SessionFileAgent::Cursor => {
            bail!(
                "Cursor sessions are a read-only native format; converting or exporting to Cursor \
                 is not supported"
            )
        }
        SessionFileAgent::CopilotChat => {
            bail!(
                "VS Code Copilot Chat sessions are a read-only native format; converting or \
                 exporting to Copilot Chat is not supported"
            )
        }
        SessionFileAgent::Windsurf => {
            bail!(
                "Windsurf Cascade conversations are a read-only native format; converting or \
                 exporting to Windsurf is not supported"
            )
        }
        SessionFileAgent::Zed => {
            bail!(
                "Zed agent threads are a read-only native format; converting or exporting to Zed \
                 is not supported"
            )
        }
        SessionFileAgent::Muse => {
            bail!(
                "Muse Code session logs are a read-only native format: their frames carry content \
                 hashes and per-stream sequences, and a Muse conversation is continued through \
                 its session host (MSP session/fork); converting or exporting to Muse is not \
                 supported"
            )
        }
        SessionFileAgent::Zcode => {
            bail!(
                "ZCode session stores are read-only here until Agent Harbor's ZCode session \
                 writer exists (milestones/2026-11-23-Zai-ZCode-Integration.milestones.org M10); \
                 converting or exporting to ZCode is not supported"
            )
        }
        // Writes a `messages.jsonl`; resuming it under a new session id also
        // needs MiniMax Code's database rows (`ah_agents::minimax_code_session`).
        SessionFileAgent::MinimaxCode => {
            Box::new(ah_agents::minimax_code_session::MinimaxCodeSessionWriter::new())
        }
    };
    Ok(writer)
}

/// The agents [`writer_for_agent`] writes (given a target version), as
/// production [`AgentType`]s, in [`SessionFileAgent`] declaration order.
///
/// `ah session-file convert` and AHR export build their writer here, while the
/// forker registers its own list
/// (`ah_agents::session_writer_registry::production_session_writer_agent_types`).
/// The two maps are written by hand, so
/// `test_session_supervision_registry_writer_maps_agree` (in
/// `tests/session_supervision_registry_single_source.rs`) requires them to
/// name the same agents, and those to be the recovery capability registry's
/// AHR import targets plus the writers it names.
pub fn session_file_writer_agent_types() -> Vec<AgentType> {
    // A version for the writers that stamp one; no writer reads it here.
    let version = TargetVersion {
        version: "0.0.0".to_string(),
        source: TargetVersionSource::Flag,
        binary: None,
    };
    SessionFileAgent::value_variants()
        .iter()
        .copied()
        .filter(|agent| writer_for_agent(*agent, Some(&version)).is_ok())
        .map(SessionFileAgent::to_agent_type)
        .collect()
}

pub(crate) fn write_session_content(
    output: &Path,
    content: &SessionFileContent,
    overwrite: bool,
) -> Result<()> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create output directory {}", parent.display()))?;
    }
    if output.exists() && !overwrite {
        bail!(
            "output already exists: {} (pass --overwrite to replace)",
            output.display()
        );
    }
    std::fs::write(output, &content.bytes).with_context(|| {
        format!(
            "failed to write converted session file {}",
            output.display()
        )
    })
}

fn native_session_summary(session: &NativeSessionRead) -> NativeSessionSummary {
    let mut entry_type_counts = BTreeMap::new();
    for event in &session.events {
        *entry_type_counts
            .entry(entry_type_name(&event.entry_type).to_string())
            .or_insert(0) += 1;
    }
    let identity = &session.identity;
    let (session_id, session_id_source) =
        match (&identity.metadata_session_id, &identity.path_session_id) {
            (Some(id), _) => (Some(id.clone()), Some(SessionIdSource::Metadata)),
            (None, Some(id)) => (Some(id.clone()), Some(SessionIdSource::Path)),
            (None, None) => (None, None),
        };
    let cwd = match identity.metadata_cwds.as_slice() {
        [cwd] => Some(cwd.clone()),
        _ => None,
    };
    NativeSessionSummary {
        path: session.path.clone(),
        agent: session.source_agent,
        session_id,
        session_id_source,
        cwd_source: cwd.is_some().then_some(CwdSource::Metadata),
        cwd,
        recorded_cwds: identity.metadata_cwds.clone(),
        event_count: session.events.len(),
        parsed_event_count: session.timeline.events.len(),
        skipped_line_count: session.skipped_lines,
        lossy_fallback: None,
        entry_type_counts,
        live_state: read_live_state(session),
    }
}

fn entry_type_name(entry: &SessionEntryType) -> &'static str {
    match entry {
        SessionEntryType::AgentMessage {
            is_thinking: true, ..
        } => "thinking",
        SessionEntryType::AgentMessage { .. } => "agent_message",
        SessionEntryType::UserMessage { .. } => "user_message",
        SessionEntryType::ToolUse { .. } => "tool_use",
        SessionEntryType::ToolResult { .. } => "tool_result",
        SessionEntryType::SessionHeader { .. } => "session_header",
        SessionEntryType::Unknown { .. } => "unknown",
    }
}

fn format_native_session_summary(summary: &NativeSessionSummary) -> String {
    let mut out = String::new();
    out.push_str(&format!("Path:          {}\n", summary.path.display()));
    out.push_str(&format!("Agent:         {}\n", summary.agent.as_str()));
    out.push_str(&format!(
        "Session ID:    {}\n",
        match (&summary.session_id, summary.session_id_source) {
            (Some(id), Some(from)) => format!("{id} (from {from})"),
            _ => "(none recorded)".to_string(),
        }
    ));
    let cwd = match (&summary.cwd, summary.recorded_cwds.len()) {
        (Some(cwd), _) => format!("{} (from metadata)", cwd.display()),
        (None, 0) => "(none recorded)".to_string(),
        (None, _) => format!(
            "(several recorded: {})",
            summary
                .recorded_cwds
                .iter()
                .map(|cwd| cwd.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    out.push_str(&format!("CWD:           {cwd}\n"));
    out.push_str(&format!("Events:        {}\n", summary.event_count));
    out.push_str(&format!("Parsed events: {}\n", summary.parsed_event_count));
    out.push_str(&format!("Skipped lines: {}\n", summary.skipped_line_count));
    if let Some(lossy) = &summary.lossy_fallback {
        out.push_str(&format!(
            "Lossy input:   yes ({} is missing)\n",
            lossy.missing_full.display()
        ));
    }
    if !summary.entry_type_counts.is_empty() {
        out.push_str("Entry types:\n");
        for (name, count) in &summary.entry_type_counts {
            out.push_str(&format!("  {name}: {count}\n"));
        }
    }
    let (live, items) = session_live_state::format_live_state(summary.live_state.as_deref());
    out.push_str(&format!("Live state:    {live}\n"));
    for item in items {
        out.push_str(&format!("  {item}\n"));
    }
    out
}

/// What `ah session-file inspect-ahr --prevented-halts --json` prints: the
/// prevented-halt episodes a recording's session counted and the per-leaf
/// totals (`specs/Prevented-Halts-Metric.md` § "The developer tool"; the
/// schema is documented in `specs/CLI/session.md` § "ah session-file").
///
/// The output is deterministic: fields serialize in declaration order,
/// `episodes` are in the order the fold first counted them (recorded order),
/// and `leaves` in the order of the leaf table, exactly as the session's
/// publication lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreventedHaltsReport {
    /// The recorded session's id (its last `session_metadata` event), or
    /// `null` when the recording names none.
    pub session_id: Option<String>,
    /// The number of counted episodes: the published `count`.
    pub count: u64,
    /// Every counted episode, each in its final leaf.
    pub episodes: Vec<PreventedHaltEpisodeRow>,
    /// The published per-leaf totals, non-zero leaves only.
    pub leaves: Vec<PreventedHaltLeafTotal>,
}

/// One counted episode in a [`PreventedHaltsReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreventedHaltEpisodeRow {
    /// The `timestamp` of the source event the episode was counted from.
    pub timestamp: u64,
    /// The leaf key the episode ends in (after any later refinement).
    pub leaf: String,
    /// The leaf's user-facing name, from the leaf table.
    pub name: String,
    /// The Counted-Events row the episode was selected by
    /// (`ah_analytics::prevented_halts::source`).
    pub source: String,
    /// The episode's dedup key after the session id, one string per
    /// component.
    pub dedup_key: Vec<String>,
}

/// One leaf's total in a [`PreventedHaltsReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreventedHaltLeafTotal {
    /// The leaf key.
    pub leaf: String,
    /// The leaf's user-facing name, from the leaf table.
    pub name: String,
    /// The episodes counted in the leaf.
    pub count: u64,
}

impl PreventedHaltsReport {
    /// The report of `found`: its episodes as listed, and the totals and
    /// count of its publication, which is the level the session's host
    /// publishes for the same history.
    fn from_episodes(found: &ah_analytics::PreventedHaltEpisodes) -> Self {
        let (count, leaves) = match &found.publication {
            SessionEvent::PreventedHalts(level) => (
                level.count,
                level
                    .leaves
                    .iter()
                    .map(|entry| {
                        let leaf = String::from_utf8_lossy(&entry.leaf).into_owned();
                        PreventedHaltLeafTotal {
                            name: prevented_halt_leaf_name(&leaf),
                            leaf,
                            count: entry.count,
                        }
                    })
                    .collect(),
            ),
            // `episodes_of_history` always publishes the level; anything else
            // would be a defect there, and reporting no totals keeps it
            // visible next to the episode list rather than hiding it.
            _ => (0, Vec::new()),
        };
        Self {
            session_id: Some(found.session_id.clone()).filter(|id| !id.is_empty()),
            count,
            episodes: found
                .episodes
                .iter()
                .map(|episode| PreventedHaltEpisodeRow {
                    timestamp: episode.timestamp,
                    leaf: episode.leaf.key.to_string(),
                    name: episode.leaf.name.to_string(),
                    source: episode.source.to_string(),
                    dedup_key: episode.dedup_key_parts().into_iter().map(str::to_string).collect(),
                })
                .collect(),
            leaves,
        }
    }
}

/// The user-facing name of the leaf `key`, from the one leaf table; the key
/// itself for a key the table does not hold (which the fold never produces).
fn prevented_halt_leaf_name(key: &str) -> String {
    ah_analytics::prevented_halts::leaf::name_of(key).unwrap_or(key).to_string()
}

/// The text form of [`PreventedHaltsReport`]: the total, one line per
/// episode, then the per-leaf totals written `<count> × <name> (<key>)`.
fn format_prevented_halts_report(report: &PreventedHaltsReport) -> String {
    let mut out = format!("Prevented halts: {}", report.count);
    match &report.session_id {
        Some(id) => out.push_str(&format!(" (session {id})\n")),
        None => out.push_str(" (the recording names no session)\n"),
    }
    if report.episodes.is_empty() {
        out.push_str("\nEpisodes: none\n");
    } else {
        out.push_str("\nEpisodes:\n");
        for episode in &report.episodes {
            out.push_str(&format!(
                "  t={}  {}  {}  source={}  dedup={}\n",
                episode.timestamp,
                episode.leaf,
                episode.name,
                episode.source,
                episode.dedup_key.join(","),
            ));
        }
    }
    if report.leaves.is_empty() {
        out.push_str("\nTotals: none\n");
    } else {
        out.push_str("\nTotals:\n");
        for total in &report.leaves {
            out.push_str(&format!(
                "  {} × {} ({})\n",
                total.count, total.name, total.leaf
            ));
        }
    }
    out
}

/// Refuse a file too short to hold one AHR block header (a 0-byte file
/// among them): it is not an AHR recording.
///
/// The AHR reader treats an end of file where a block header should start
/// as the end of the recording, so on its own it reads such a file as an
/// empty recording. That is right for the plain `inspect-ahr` summary, which
/// reports what the file holds, but `--prevented-halts` would then report
/// "0 prevented halts" for a file that holds no session at all
/// (`specs/CLI/session.md` § "ah session-file"). A missing file is left to
/// the reader, whose error already names it.
fn require_ahr_block_header(path: &Path) -> Result<()> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Ok(());
    };
    let header = ah_recorder::format::BLOCK_HEADER_SIZE as u64;
    if metadata.is_file() && metadata.len() < header {
        bail!(
            "{} is not an AHR recording: it is {} bytes long, shorter than one AHR block header ({header} bytes)",
            path.display(),
            metadata.len()
        );
    }
    Ok(())
}

pub(crate) fn read_ahr_events(path: &Path) -> Result<Vec<AhrEvent>> {
    reject_json_recording_file(path)?;
    let mut reader = AhrReader::new(path)
        .with_context(|| format!("failed to open AHR recording {}", path.display()))?;
    reader
        .read_all_events()
        .with_context(|| format!("failed to read AHR recording {}", path.display()))
}

pub(crate) fn read_ahr_records(path: &Path) -> Result<Vec<Record>> {
    reject_json_recording_file(path)?;
    let mut reader = AhrReader::new(path)
        .with_context(|| format!("failed to open AHR recording {}", path.display()))?;
    reader
        .read_all_records()
        .with_context(|| format!("failed to read raw AHR records from {}", path.display()))
}

fn reject_json_recording_file(path: &Path) -> Result<()> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return Ok(()),
    };
    let mut buf = [0u8; 256];
    let n = file.read(&mut buf).unwrap_or(0);
    let first = buf[..n].iter().copied().find(|b| !b.is_ascii_whitespace());
    if matches!(first, Some(b'{' | b'[')) {
        bail!(
            "{} looks like JSON, not a binary AHR recording. `ah session recording --json` downloads REST recording JSON; use a local events.ahr file with `ah session-file inspect-ahr` or `ah session export`.",
            path.display()
        );
    }
    Ok(())
}

fn ahr_event_json((index, event): (usize, &AhrEvent)) -> AhrEventJson {
    match event {
        AhrEvent::Data {
            ts_ns,
            start_byte_off,
            data,
        } => AhrEventJson::Data {
            index,
            timestamp_ns: *ts_ns,
            byte_offset: *start_byte_off,
            data: String::from_utf8_lossy(data).to_string(),
        },
        AhrEvent::Snapshot(snapshot) => AhrEventJson::Snapshot {
            index,
            timestamp_ns: snapshot.ts_ns,
            label: snapshot.label.clone(),
        },
        AhrEvent::Resize { ts_ns, cols, rows } => AhrEventJson::Resize {
            index,
            timestamp_ns: *ts_ns,
            cols: *cols,
            rows: *rows,
        },
        AhrEvent::AgentEvent {
            ts_ns,
            event_idx,
            event_kind_tag,
            payload,
        } => AhrEventJson::AgentEvent {
            index,
            timestamp_ns: *ts_ns,
            event_idx: *event_idx,
            event_kind_tag: *event_kind_tag,
            payload: String::from_utf8_lossy(payload).to_string(),
        },
    }
}

fn ahr_raw_record_json((index, record): (usize, &Record)) -> AhrRawRecordJson {
    match record {
        Record::Data(record) => AhrRawRecordJson::Data {
            index,
            timestamp_ns: record.header.ts_ns,
            byte_offset: record.start_byte_off,
            byte_len: record.bytes.len(),
        },
        Record::Resize(record) => AhrRawRecordJson::Resize {
            index,
            timestamp_ns: record.header.ts_ns,
            cols: record.cols,
            rows: record.rows,
        },
        Record::Input(record) => AhrRawRecordJson::Input {
            index,
            timestamp_ns: record.header.ts_ns,
            byte_len: record.bytes.len(),
        },
        Record::Mark(record) => AhrRawRecordJson::Mark {
            index,
            timestamp_ns: record.header.ts_ns,
            code: record.code,
            value: record.val,
        },
        Record::Snapshot(record) => AhrRawRecordJson::Snapshot {
            index,
            timestamp_ns: record.header.ts_ns,
            snapshot_id: record.snapshot_id,
            anchor_byte: record.anchor_byte,
            expected_event_index: record.expected_event_index(),
            observed_event_index: record.observed_event_idx,
            label: (!record.label.is_empty()).then(|| record.label.clone()),
        },
        Record::AgentEvent(record) => AhrRawRecordJson::AgentEvent {
            index,
            timestamp_ns: record.header.ts_ns,
            event_idx: record.event_idx,
            event_kind_tag: record.event_kind_tag,
            payload_bytes: record.payload.len(),
        },
        Record::SnapshotManifest(record) => AhrRawRecordJson::SnapshotManifest {
            index,
            timestamp_ns: record.header.ts_ns,
            json_bytes: record.json.len(),
        },
        Record::SnapshotBlob(record) => AhrRawRecordJson::SnapshotBlob {
            index,
            timestamp_ns: record.header.ts_ns,
            algorithm: record.algorithm.clone(),
            hash: record.hash.clone(),
            compressed: record.compressed,
            compressed_size: record.compressed_size,
            uncompressed_size: record.uncompressed_size,
        },
        Record::SnapshotIndex(record) => AhrRawRecordJson::SnapshotIndex {
            index,
            timestamp_ns: record.header.ts_ns,
            entries: record.entries.len(),
        },
    }
}

fn ahr_raw_record_type(record: &Record) -> &'static str {
    match record {
        Record::Data(_) => "data",
        Record::Resize(_) => "resize",
        Record::Input(_) => "input",
        Record::Mark(_) => "mark",
        Record::Snapshot(_) => "snapshot",
        Record::AgentEvent(_) => "agent_event",
        Record::SnapshotManifest(_) => "snapshot_manifest",
        Record::SnapshotBlob(_) => "snapshot_blob",
        Record::SnapshotIndex(_) => "snapshot_index",
    }
}

fn summarize_ahr_file(path: &Path, events: &[AhrEvent], records: &[Record]) -> AhrSummary {
    let mut summary = AhrSummary {
        path: path.to_path_buf(),
        event_count: events.len(),
        raw_record_count: records.len(),
        data_events: 0,
        resize_events: 0,
        snapshot_events: 0,
        agent_events: 0,
        total_data_bytes: 0,
        raw_data_bytes: 0,
        raw_input_bytes: 0,
        raw_record_type_counts: BTreeMap::new(),
        first_timestamp_ns: None,
        last_timestamp_ns: None,
    };
    for record in records {
        *summary
            .raw_record_type_counts
            .entry(ahr_raw_record_type(record).to_string())
            .or_insert(0) += 1;
        match record {
            Record::Data(record) => summary.raw_data_bytes += record.bytes.len(),
            Record::Input(record) => summary.raw_input_bytes += record.bytes.len(),
            Record::Resize(_)
            | Record::Mark(_)
            | Record::Snapshot(_)
            | Record::AgentEvent(_)
            | Record::SnapshotManifest(_)
            | Record::SnapshotBlob(_)
            | Record::SnapshotIndex(_) => {}
        }
    }
    for event in events {
        let ts = match event {
            AhrEvent::Data { ts_ns, data, .. } => {
                summary.data_events += 1;
                summary.total_data_bytes += data.len();
                *ts_ns
            }
            AhrEvent::Snapshot(snapshot) => {
                summary.snapshot_events += 1;
                snapshot.ts_ns
            }
            AhrEvent::Resize { ts_ns, .. } => {
                summary.resize_events += 1;
                *ts_ns
            }
            AhrEvent::AgentEvent { ts_ns, .. } => {
                summary.agent_events += 1;
                *ts_ns
            }
        };
        summary.first_timestamp_ns =
            Some(summary.first_timestamp_ns.map_or(ts, |first| first.min(ts)));
        summary.last_timestamp_ns = Some(summary.last_timestamp_ns.map_or(ts, |last| last.max(ts)));
    }
    summary
}

fn format_ahr_summary(summary: &AhrSummary) -> String {
    let mut out = format!(
        "Path:         {}\nEvents:       {}\nRaw records:  {}\nData:         {} ({} bytes)\nResize:       {}\nSnapshots:    {}\nAgent events: {}\nRaw data:     {} bytes\nRaw input:    {} bytes\nFirst ts ns:  {}\nLast ts ns:   {}\n",
        summary.path.display(),
        summary.event_count,
        summary.raw_record_count,
        summary.data_events,
        summary.total_data_bytes,
        summary.resize_events,
        summary.snapshot_events,
        summary.agent_events,
        summary.raw_data_bytes,
        summary.raw_input_bytes,
        summary
            .first_timestamp_ns
            .map(|ts| ts.to_string())
            .unwrap_or_else(|| "-".to_string()),
        summary
            .last_timestamp_ns
            .map(|ts| ts.to_string())
            .unwrap_or_else(|| "-".to_string()),
    );
    if !summary.raw_record_type_counts.is_empty() {
        out.push_str("Raw record types:\n");
        for (record_type, count) in &summary.raw_record_type_counts {
            out.push_str(&format!("  {record_type}: {count}\n"));
        }
    }
    out
}

impl SessionFileAgent {
    pub fn from_export_format(format: &str) -> Result<Self> {
        match format {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "goose" => Ok(Self::Goose),
            "opencode" => Ok(Self::Opencode),
            "grok" => Ok(Self::Grok),
            "gemini" => Ok(Self::Gemini),
            "qwen" => Ok(Self::Qwen),
            "copilot" => bail!(
                "Copilot events.jsonl is a read-only native format; AHR export to Copilot is not supported"
            ),
            "antigravity" | "agy" => Ok(Self::AntiGravity),
            "cursor" => bail!(
                "Cursor sessions are a read-only native format; AHR export to Cursor is not supported"
            ),
            "copilot-chat" => bail!(
                "VS Code Copilot Chat sessions are a read-only native format; AHR export to Copilot \
                 Chat is not supported"
            ),
            "windsurf" => bail!(
                "Windsurf Cascade conversations are a read-only native format; AHR export to \
                 Windsurf is not supported"
            ),
            "zed" => bail!(
                "Zed agent threads are a read-only native format; AHR export to Zed is not supported"
            ),
            "muse" => bail!(
                "Muse Code session logs are a read-only native format; a Muse conversation is \
                 continued through its session host (MSP session/fork), so AHR export to Muse is \
                 not supported"
            ),
            _ => bail!(
                "unsupported session export format `{format}`; expected claude-code, codex, opencode, goose, grok, gemini, qwen, or antigravity"
            ),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionFileAgent::ClaudeCode => "claude-code",
            SessionFileAgent::Codex => "codex",
            SessionFileAgent::Goose => "goose",
            SessionFileAgent::Opencode => "opencode",
            SessionFileAgent::Grok => "grok",
            SessionFileAgent::Gemini => "gemini",
            SessionFileAgent::Qwen => "qwen",
            SessionFileAgent::Copilot => "copilot",
            SessionFileAgent::AntiGravity => "antigravity",
            SessionFileAgent::Cursor => "cursor",
            SessionFileAgent::CopilotChat => "copilot-chat",
            SessionFileAgent::Windsurf => "windsurf",
            SessionFileAgent::Zed => "zed",
            SessionFileAgent::Muse => "muse",
            SessionFileAgent::Zcode => "zcode",
            SessionFileAgent::MinimaxCode => "minimax-code",
        }
    }

    /// The file names this agent's discovery accepts, phrased for errors.
    pub fn accepted_session_files(self) -> &'static str {
        match self {
            SessionFileAgent::ClaudeCode => {
                "expected <session-id>.jsonl files (as under ~/.claude/projects/<slug>/)"
            }
            SessionFileAgent::Codex => {
                "expected rollout-<timestamp>-<id>.jsonl or <id>.rollout.jsonl files (as under ~/.codex/sessions/)"
            }
            SessionFileAgent::Goose => "expected sessions.db or legacy *.jsonl session files",
            SessionFileAgent::Opencode => {
                "expected opencode.db, opencode-stable.db or storage/session/<project>/ses_*.json files"
            }
            SessionFileAgent::Grok => "expected chat_history.jsonl files",
            SessionFileAgent::Gemini => {
                "expected session-*.jsonl (or legacy session-*.json) files under chats/"
            }
            SessionFileAgent::Qwen => "expected <session-id>.jsonl files under chats/",
            SessionFileAgent::Copilot => "expected events.jsonl files under session-state/<id>/",
            SessionFileAgent::AntiGravity => agy_source::ACCEPTED_TRANSCRIPTS_HINT,
            SessionFileAgent::Cursor => {
                "expected chats/<hash>/<id>/store.db, agent-transcripts/<id>/<id>.jsonl or \
                 Cursor/User/globalStorage/state.vscdb files (as under ~/.cursor/)"
            }
            SessionFileAgent::CopilotChat => {
                "expected workspaceStorage/<window>/chatSessions/<id>.json or .jsonl, or \
                 globalStorage/emptyWindowChatSessions/<id>.json files (as under the VS Code \
                 User directory)"
            }
            SessionFileAgent::Windsurf => {
                "expected cascade/<id>.pb files (as under ~/.codeium/windsurf/)"
            }
            SessionFileAgent::Zed => {
                "expected threads/threads.db, threads/threads-db.1.mdb/data.mdb or \
                 conversations/*.zed.json files (as under ~/Library/Application Support/Zed/ or \
                 ~/.local/share/zed/)"
            }
            SessionFileAgent::Muse => {
                "expected session.jsonl files (as under \
                 ~/.local/share/muse/sessions/<YYYY>/<MM>/<DD>/<id>/)"
            }
            SessionFileAgent::Zcode => "expected the .zcode/cli/db/db.sqlite store (as under ~/)",
            SessionFileAgent::MinimaxCode => {
                "expected messages.jsonl files (as under \
                 ~/.minimax/v2/sessions/<YYYY>/<MM>/<DD>/<time>-session_<id>/)"
            }
        }
    }

    /// The extension of a converted file (`<session-id>.<ext>`, R3); it is
    /// the writer's [`AgentSessionWriter::file_extension`], which
    /// `default_extension_is_the_writers_file_extension` checks for every
    /// agent with a writer.
    fn default_extension(self) -> &'static str {
        match self {
            SessionFileAgent::ClaudeCode => "jsonl",
            SessionFileAgent::Codex => "rollout.jsonl",
            // Both writers produce a SQLite store, like goose's own
            // `sessions.db` and opencode's `opencode.db` (or
            // `opencode-<channel>.db`). A `.jsonl` (`.json`) name would also
            // send ah's reader down the legacy JSONL (single-JSON) path.
            SessionFileAgent::Goose => "db",
            SessionFileAgent::Opencode => "db",
            SessionFileAgent::Grok => "jsonl",
            SessionFileAgent::Gemini => "jsonl",
            SessionFileAgent::Qwen => "jsonl",
            SessionFileAgent::Copilot => "jsonl",
            SessionFileAgent::AntiGravity => "jsonl",
            // Read-only: no writer, so nothing is ever named with it.
            SessionFileAgent::Cursor
            | SessionFileAgent::CopilotChat
            | SessionFileAgent::Windsurf
            | SessionFileAgent::Zed
            | SessionFileAgent::Muse
            | SessionFileAgent::Zcode
            | SessionFileAgent::MinimaxCode => "jsonl",
        }
    }

    pub(crate) fn to_agent_type(self) -> AgentType {
        match self {
            SessionFileAgent::ClaudeCode => AgentType::ClaudeCode,
            SessionFileAgent::Codex => AgentType::Codex,
            SessionFileAgent::Goose => AgentType::Goose,
            SessionFileAgent::Opencode => AgentType::OpenCode,
            SessionFileAgent::Grok => AgentType::Grok,
            SessionFileAgent::Gemini => AgentType::Gemini,
            SessionFileAgent::Qwen => AgentType::Qwen,
            SessionFileAgent::Copilot => AgentType::Copilot,
            SessionFileAgent::AntiGravity => AgentType::AntiGravity,
            SessionFileAgent::Cursor => AgentType::Cursor,
            SessionFileAgent::CopilotChat => AgentType::CopilotChat,
            SessionFileAgent::Windsurf => AgentType::Windsurf,
            SessionFileAgent::Zed => AgentType::Zed,
            SessionFileAgent::Muse => AgentType::Muse,
            SessionFileAgent::Zcode => AgentType::Zcode,
            SessionFileAgent::MinimaxCode => AgentType::MinimaxCode,
        }
    }

    pub(crate) fn from_agent_type(agent_type: &AgentType) -> Option<Self> {
        match agent_type {
            AgentType::ClaudeCode => Some(SessionFileAgent::ClaudeCode),
            AgentType::Codex => Some(SessionFileAgent::Codex),
            AgentType::Goose => Some(SessionFileAgent::Goose),
            AgentType::OpenCode => Some(SessionFileAgent::Opencode),
            AgentType::Grok => Some(SessionFileAgent::Grok),
            AgentType::Gemini => Some(SessionFileAgent::Gemini),
            AgentType::Qwen => Some(SessionFileAgent::Qwen),
            AgentType::Copilot => Some(SessionFileAgent::Copilot),
            AgentType::AntiGravity => Some(SessionFileAgent::AntiGravity),
            AgentType::Cursor => Some(SessionFileAgent::Cursor),
            AgentType::CopilotChat => Some(SessionFileAgent::CopilotChat),
            AgentType::Windsurf => Some(SessionFileAgent::Windsurf),
            AgentType::Zed => Some(SessionFileAgent::Zed),
            AgentType::Muse => Some(SessionFileAgent::Muse),
            AgentType::Zcode => Some(SessionFileAgent::Zcode),
            AgentType::MinimaxCode => Some(SessionFileAgent::MinimaxCode),
            AgentType::MockAgent | AgentType::Unknown(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEventKind, ToolResult};
    use ah_recorder::format::{
        EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE, RecAgentEvent,
        RecData, RecInput, RecMark,
    };
    use ah_recorder::{AhrWriter, WriterConfig};
    use std::io::Write as _;
    use tempfile::TempDir;

    /// A session ID read from the source names the output file, so one that
    /// holds a path separator is refused rather than writing outside the
    /// output directory (`resume-ahr` and `export` of a crafted AHR).
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_id_never_names_a_file_outside_the_output_directory() {
        let dir = PathBuf::from("/out");
        for id in ["../escape", "a/b", "/abs", "a\\b", ""] {
            let result = target_output_path(
                ConvertOutput::Directory(dir.clone()),
                id,
                SessionFileAgent::Goose,
            );
            assert!(result.is_err(), "{id:?} must be refused, got {result:?}");
        }
        let path = target_output_path(
            ConvertOutput::Directory(dir.clone()),
            "session-1",
            SessionFileAgent::Goose,
        )
        .expect("a plain ID names a file in the directory");
        assert_eq!(path.parent(), Some(dir.as_path()));
    }

    /// A converted file is named with the extension of the format its writer
    /// produces, for every agent that has a writer (Copilot is read-only), so
    /// the two cannot drift apart again (they did for Goose and OpenCode).
    #[test]
    #[serial_test::parallel(env)]
    fn default_extension_is_the_writers_file_extension() {
        let version = TargetVersion {
            version: "1.2.3".to_string(),
            source: TargetVersionSource::Flag,
            binary: None,
        };
        for agent in SessionFileAgent::value_variants() {
            match writer_for_agent(*agent, Some(&version)) {
                Ok(writer) => assert_eq!(
                    agent.default_extension(),
                    writer.file_extension(),
                    "{}",
                    agent.as_str()
                ),
                Err(_) => assert!(
                    matches!(
                        agent,
                        SessionFileAgent::Copilot
                            | SessionFileAgent::Cursor
                            | SessionFileAgent::CopilotChat
                            | SessionFileAgent::Windsurf
                            | SessionFileAgent::Zed
                            | SessionFileAgent::Muse
                            | SessionFileAgent::Zcode
                    ),
                    "{}",
                    agent.as_str()
                ),
            }
        }
    }

    struct SessionFileTestLog {
        path: PathBuf,
    }

    impl SessionFileTestLog {
        fn new(name: &str) -> Result<Self> {
            let directory =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/session-file-cli");
            std::fs::create_dir_all(&directory)?;
            let path = directory.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={name}\n"))?;
            Ok(Self { path })
        }

        fn append(&self, message: impl AsRef<str>) -> Result<()> {
            let mut file = std::fs::OpenOptions::new().append(true).open(&self.path)?;
            writeln!(file, "{}", message.as_ref())?;
            Ok(())
        }

        fn hint(&self) -> String {
            let bytes = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({bytes} bytes)", self.path.display())
        }
    }

    fn copilot_native_fixture(cwd: &Path, session_id: &str) -> String {
        let start_id = uuid::Uuid::new_v4().to_string();
        let user_id = uuid::Uuid::new_v4().to_string();
        [
            serde_json::json!({
                "type": "session.start",
                "data": {
                    "sessionId": session_id,
                    "version": 1,
                    "producer": "copilot-agent",
                    "copilotVersion": "1.0.40",
                    "startTime": "2026-08-16T10:00:00.000Z",
                    "context": {"cwd": cwd}
                },
                "id": start_id,
                "timestamp": "2026-08-16T10:00:00.010Z",
                "parentId": null
            }),
            serde_json::json!({
                "type": "user.message",
                "data": {"content": "Inspect the Copilot session."},
                "id": user_id,
                "timestamp": "2026-08-16T10:00:01.000Z",
                "parentId": start_id
            }),
            serde_json::json!({
                "type": "assistant.message",
                "data": {"messageId": "message-1", "content": "Copilot session inspected."},
                "id": uuid::Uuid::new_v4().to_string(),
                "timestamp": "2026-08-16T10:00:02.000Z",
                "parentId": user_id
            }),
        ]
        .into_iter()
        .map(|event| event.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n"
    }

    /// The working directory [`sample_timeline`] records: a fictional
    /// directory, absolute on the platform the tests run on (a rooted Unix
    /// path is not absolute on Windows, where the converter rightly refuses
    /// it as a local working directory).
    fn sample_timeline_cwd() -> PathBuf {
        PathBuf::from(ah_test_paths::platform_absolute(
            "/tmp/session-file-cli-test",
        ))
    }

    fn sample_timeline(agent_type: AgentType) -> ObservedEventTimeline {
        let metadata =
            SessionMetadata::new("session-file-cli-test".to_string(), sample_timeline_cwd())
                .with_model("test-model")
                .with_provider("test-provider");
        let mut timeline = ObservedEventTimeline::new(agent_type, metadata);
        timeline.push_event(ObservedEvent::new(
            "user-1".to_string(),
            ObservedEventKind::UserMessage {
                content: "Please inspect this repository".to_string(),
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "assistant-1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I will inspect the repository.".to_string(),
                is_thinking: false,
            },
            1,
        ));
        timeline.push_event(ObservedEvent::new(
            "tool-1".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({"command": "git status --short"}),
                result: ToolResult::success(""),
                duration_ms: 10,
            },
            2,
        ));
        timeline
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn converts_claude_session_file_to_codex_with_existing_infrastructure() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join(".claude/projects/-tmp-session-file-cli-test/session.jsonl");
        std::fs::create_dir_all(input.parent().unwrap()).expect("input parent");

        let writer = ClaudeCodeSessionWriter::new("2.0.0".to_string());
        let timeline = sample_timeline(AgentType::ClaudeCode);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate claude fixture");
        std::fs::write(&input, content.bytes).expect("write claude fixture");

        let output = temp.path().join("converted.rollout.jsonl");
        // The fixture's recorded cwd (`sample_timeline_cwd`) is fictional;
        // R4 refuses a missing directory without the flag.
        let identity = IdentityOverrides {
            allow_missing_cwd: true,
            ..IdentityOverrides::default()
        };
        let result = convert_native_session_file(
            &input,
            ConvertOutput::File(output.clone()),
            ConvertNativeSessionOptions {
                prepare: PrepareConversionOptions {
                    read: NativeReadOptions::default(),
                    identity: &identity,
                    lossy_fallback: None,
                    target_agent: SessionFileAgent::Codex,
                    up_to_event_index: None,
                    message: Some("Continue from this converted session."),
                    target_version: Some("0.128.0"),
                },
                overwrite: false,
            },
        )
        .await
        .expect("convert session");

        assert_eq!(result.from, SessionFileAgent::ClaudeCode);
        assert_eq!(result.to, SessionFileAgent::Codex);
        // The Claude Code sessionId and cwd are the source's metadata; Codex
        // thread IDs are UUIDs, so the non-UUID fixture ID is replaced.
        assert_eq!(
            result.identity.session_id_source,
            SessionIdSource::Generated
        );
        assert_eq!(
            result.identity.replaced_session_id.as_ref().map(|r| r.session_id.as_str()),
            Some("session-file-cli-test")
        );
        assert_eq!(result.cwd, Some(sample_timeline_cwd()));
        assert_eq!(result.identity.cwd_source, Some(CwdSource::Metadata));
        assert!(
            result.input_events >= 2,
            "expected watcher to parse fixture events"
        );
        let output_text = std::fs::read_to_string(&output).expect("read output");
        assert!(output_text.contains("session_meta"));
        assert!(output_text.contains("Continue from this converted session."));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn converts_claude_session_file_to_antigravity_with_existing_infrastructure() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join(".claude/projects/-tmp-session-file-cli-test/session.jsonl");
        std::fs::create_dir_all(input.parent().unwrap()).expect("input parent");

        let writer = ClaudeCodeSessionWriter::new("2.0.0".to_string());
        let timeline = sample_timeline(AgentType::ClaudeCode);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate claude fixture");
        std::fs::write(&input, content.bytes).expect("write claude fixture");

        let output = temp.path().join("transcript.jsonl");
        let result = convert_native_session_file(
            &input,
            ConvertOutput::File(output.clone()),
            ConvertNativeSessionOptions {
                prepare: PrepareConversionOptions {
                    read: NativeReadOptions::default(),
                    identity: &IdentityOverrides::default(),
                    lossy_fallback: None,
                    target_agent: SessionFileAgent::AntiGravity,
                    up_to_event_index: None,
                    message: Some("Continue from this converted session."),
                    target_version: None,
                },
                overwrite: false,
            },
        )
        .await
        .expect("convert session to antigravity");

        assert_eq!(result.from, SessionFileAgent::ClaudeCode);
        assert_eq!(result.to, SessionFileAgent::AntiGravity);
        assert!(
            result.input_events >= 2,
            "expected watcher to parse fixture events"
        );
        // agy's real transcript vocabulary: USER_INPUT for user turns,
        // PLANNER_RESPONSE for assistant turns, and a result entry typed after
        // the tool that ran. An earlier revision asserted `user`/`assistant`/
        // `tool_result`, a schema agy never emits.
        let output_text = std::fs::read_to_string(&output).expect("read output");
        assert!(
            output_text.contains("\"type\":\"USER_INPUT\""),
            "output: {output_text}"
        );
        assert!(
            output_text.contains("\"type\":\"PLANNER_RESPONSE\""),
            "output: {output_text}"
        );
        assert!(
            output_text.contains("\"source\":\"USER_EXPLICIT\""),
            "output: {output_text}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn converts_antigravity_session_file_to_claude_with_existing_infrastructure() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join(
            ".gemini/antigravity-cli/brain/conv-0001/.system_generated/logs/transcript.jsonl",
        );
        std::fs::create_dir_all(input.parent().unwrap()).expect("input parent");

        let writer = AntiGravitySessionWriter::new();
        let timeline = sample_timeline(AgentType::AntiGravity);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate antigravity fixture");
        std::fs::write(&input, content.bytes).expect("write antigravity fixture");

        // This hand-written transcript has no conversation database (so no
        // workspace) and a non-UUID brain/<id>, and Claude Code finds a
        // session by `<uuid>.jsonl` in a cwd-keyed directory (R3, R4): name
        // the ID and cwd explicitly, as an operator would have to.
        let session_id = uuid::Uuid::new_v4().to_string();
        let output = temp.path().join(format!("{session_id}.jsonl"));
        let identity = IdentityOverrides {
            session_id: Some(session_id.clone()),
            cwd: Some(temp.path().to_path_buf()),
            allow_missing_cwd: false,
        };
        let result = convert_native_session_file(
            &input,
            ConvertOutput::File(output.clone()),
            ConvertNativeSessionOptions {
                prepare: PrepareConversionOptions {
                    read: NativeReadOptions::default(),
                    identity: &identity,
                    lossy_fallback: None,
                    target_agent: SessionFileAgent::ClaudeCode,
                    up_to_event_index: None,
                    message: Some("Continue from this converted session."),
                    target_version: Some("2.0.0"),
                },
                overwrite: false,
            },
        )
        .await
        .expect("convert session from antigravity to claude");

        assert_eq!(result.from, SessionFileAgent::AntiGravity);
        assert_eq!(result.to, SessionFileAgent::ClaudeCode);
        assert_eq!(result.session_id, session_id);
        assert_eq!(result.identity.session_id_source, SessionIdSource::Flag);
        assert_eq!(result.identity.cwd_source, Some(CwdSource::Flag));
        assert!(
            result.input_events >= 2,
            "expected watcher to parse fixture events"
        );
        let output_text = std::fs::read_to_string(&output).expect("read output");
        assert!(output_text.contains("Please inspect this repository"));
        assert!(output_text.contains("I will inspect the repository."));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn discovers_known_native_session_files_under_directory() {
        let temp = TempDir::new().expect("temp dir");
        let claude = temp.path().join(".claude/projects/proj/session.jsonl");
        let codex = temp.path().join(".codex/sessions/2026/06/17/session.rollout.jsonl");
        let antigravity = temp.path().join(
            ".gemini/antigravity-cli/brain/conv-0001/.system_generated/logs/transcript.jsonl",
        );
        std::fs::create_dir_all(claude.parent().unwrap()).expect("claude parent");
        std::fs::create_dir_all(codex.parent().unwrap()).expect("codex parent");
        std::fs::create_dir_all(antigravity.parent().unwrap()).expect("antigravity parent");
        std::fs::write(&claude, "{}\n").expect("claude file");
        std::fs::write(&codex, "{}\n").expect("codex file");
        std::fs::write(&antigravity, "{}\n").expect("antigravity file");

        let files = discover_session_files(temp.path(), None).expect("discover");
        let agents = files.iter().map(|file| file.agent).collect::<Vec<_>>();

        assert!(agents.contains(&SessionFileAgent::ClaudeCode));
        assert!(agents.contains(&SessionFileAgent::Codex));
        assert!(agents.contains(&SessionFileAgent::AntiGravity));
    }

    /// A pre-0.32 Codex rollout (no `session_meta`; FSA2m class M1) is read,
    /// not refused with `no-events`: the untyped header names the session,
    /// and its bare items become messages and paired tool executions.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn legacy_codex_rollout_without_session_meta_is_read() -> Result<()> {
        let log = SessionFileTestLog::new("codex-legacy-pre-session-meta")?;
        let temp = TempDir::new().context("create legacy Codex fixture")?;
        let session_id = "0b0e2f8e-1111-4111-8111-00000000c0de";
        let path = temp
            .path()
            .join(".codex/sessions/2025/07/01")
            .join(format!("rollout-2025-07-01T10-00-00-{session_id}.jsonl"));
        std::fs::create_dir_all(path.parent().context("fixture parent")?)?;
        let records = [
            serde_json::json!({"id": session_id, "timestamp": "2025-07-01T10:00:00.000Z",
                "instructions": null, "git": {"branch": "main"}}),
            serde_json::json!({"record_type": "state"}),
            serde_json::json!({"type": "message", "id": null, "role": "user",
                "content": [{"type": "input_text", "text": "Show a.txt."}]}),
            serde_json::json!({"type": "reasoning", "id": "rs_1", "content": null,
                "summary": [{"type": "summary_text", "text": "Reading it."}],
                "encrypted_content": "ZW5j"}),
            serde_json::json!({"type": "function_call", "id": "fc_1", "name": "shell",
                "arguments": "{\"command\":[\"cat\",\"a.txt\"]}", "call_id": "call_1"}),
            serde_json::json!({"type": "function_call_output", "call_id": "call_1",
                "output": "hello"}),
            serde_json::json!({"type": "message", "id": "msg_1", "role": "assistant",
                "content": [{"type": "output_text", "text": "It says hello."}]}),
        ];
        let content: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(&path, content)?;

        let session = read_native_session(
            &path,
            NativeReadOptions {
                source_agent: Some(SessionFileAgent::Codex),
                ..NativeReadOptions::default()
            },
        )
        .await;
        match &session {
            Ok(session) => log.append(format!("{:#?}", session.events))?,
            Err(error) => log.append(format!("refused: {error:#}"))?,
        }
        let session = session.with_context(|| format!("legacy rollout refused; {}", log.hint()))?;

        assert_eq!(session.skipped_lines, 0, "{}", log.hint());
        assert_eq!(
            session.identity.metadata_session_id.as_deref(),
            Some(session_id),
            "the header names the session; {}",
            log.hint()
        );
        assert!(session.orphan_tool_results.is_empty(), "{}", log.hint());
        let kinds: Vec<_> = session.timeline.events.iter().map(|event| &event.kind).collect();
        assert!(
            matches!(
                kinds.as_slice(),
                [
                    ObservedEventKind::SessionInfo { .. },
                    ObservedEventKind::UserMessage { .. },
                    ObservedEventKind::AgentMessage {
                        is_thinking: true,
                        ..
                    },
                    ObservedEventKind::ToolExecution { tool_name, result, .. },
                    ObservedEventKind::AgentMessage {
                        is_thinking: false,
                        ..
                    },
                ] if tool_name == "shell" && result.content == "hello"
            ),
            "timeline {kinds:?}; {}",
            log.hint()
        );
        Ok(())
    }

    /// A pre-0.32 Codex rollout records its working directory only in the
    /// `<environment_context>` message Codex injected after the header (FSA2m
    /// class M1). The read takes the cwd from it, so the source identity
    /// (which the audit's provenance phase and the import read), the
    /// timeline and its `SessionInfo` all carry it; the injected
    /// `<user_instructions>` are not a user prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn legacy_codex_environment_context_names_the_cwd() -> Result<()> {
        let log = SessionFileTestLog::new("codex-legacy-environment-context-cwd")?;
        let temp = TempDir::new().context("create legacy Codex fixture")?;
        let session_id = "0b0e2f8e-5555-4555-8555-00000000c0de";
        let path = temp
            .path()
            .join(".codex/sessions/2025/08/25")
            .join(format!("rollout-2025-08-25T10-00-00-{session_id}.jsonl"));
        std::fs::create_dir_all(path.parent().context("fixture parent")?)?;
        let records = [
            serde_json::json!({"id": session_id, "timestamp": "2025-08-25T10:00:00.000Z",
                "instructions": null, "git": {"branch": "main"}}),
            serde_json::json!({"record_type": "state"}),
            serde_json::json!({"type": "message", "id": null, "role": "user",
                "content": [{"type": "input_text",
                    "text": "<user_instructions>\n\nBe terse.\n\n</user_instructions>"}]}),
            serde_json::json!({"type": "message", "id": null, "role": "user",
                "content": [{"type": "input_text", "text":
                    "<environment_context>\n  <cwd>/workspace/legacy</cwd>\n  \
                     <approval_policy>on-request</approval_policy>\n</environment_context>"}]}),
            serde_json::json!({"record_type": "state"}),
            serde_json::json!({"type": "message", "id": null, "role": "user",
                "content": [{"type": "input_text", "text": "Show a.txt."}]}),
            serde_json::json!({"type": "message", "id": "msg_1", "role": "assistant",
                "content": [{"type": "output_text", "text": "It says hello."}]}),
        ];
        let content: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(&path, content)?;

        let session = read_native_session(
            &path,
            NativeReadOptions {
                source_agent: Some(SessionFileAgent::Codex),
                ..NativeReadOptions::default()
            },
        )
        .await;
        match &session {
            Ok(session) => log.append(format!(
                "identity={:#?}\nevents={:#?}",
                session.identity, session.timeline.events
            ))?,
            Err(error) => log.append(format!("refused: {error:#}"))?,
        }
        let session = session.with_context(|| format!("legacy rollout refused; {}", log.hint()))?;

        let cwd = PathBuf::from("/workspace/legacy");
        assert_eq!(
            session.identity.metadata_cwds,
            vec![cwd.clone()],
            "the source identity names the cwd; {}",
            log.hint()
        );
        assert_eq!(session.timeline.session.cwd, cwd, "{}", log.hint());
        let kinds: Vec<_> = session.timeline.events.iter().map(|event| &event.kind).collect();
        assert!(
            matches!(
                kinds.as_slice(),
                [
                    ObservedEventKind::SessionInfo { cwd: info_cwd, .. },
                    ObservedEventKind::UserMessage { content },
                    ObservedEventKind::AgentMessage { .. },
                ] if info_cwd == "/workspace/legacy" && content == "Show a.txt."
            ),
            "timeline {kinds:?}; {}",
            log.hint()
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn copilot_events_jsonl_is_discoverable_readable_and_explicitly_read_only() -> Result<()>
    {
        let log = SessionFileTestLog::new("copilot-native-read-only")?;
        let temp = TempDir::new().context("create Copilot session-file fixture")?;
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace)?;
        let session_id = uuid::Uuid::new_v4().to_string();
        let session_dir = temp.path().join(".copilot/session-state").join(&session_id);
        let events_path = session_dir.join("events.jsonl");
        std::fs::create_dir_all(&session_dir)?;
        std::fs::write(
            &events_path,
            copilot_native_fixture(&workspace, &session_id),
        )?;
        std::fs::write(
            session_dir.join("workspace.yaml"),
            "must_not_be_discovered: true\n",
        )?;
        std::fs::write(session_dir.join("checkpoint.jsonl"), "{}\n")?;

        let discovered = discover_session_files(temp.path(), None)?;
        let session = read_native_session(&events_path, NativeReadOptions::default()).await?;
        let converted = temp.path().join("converted.rollout.jsonl");
        let conversion = convert_native_session_file(
            &events_path,
            ConvertOutput::File(converted.clone()),
            ConvertNativeSessionOptions {
                prepare: PrepareConversionOptions {
                    read: NativeReadOptions::default(),
                    identity: &IdentityOverrides::default(),
                    lossy_fallback: None,
                    target_agent: SessionFileAgent::Codex,
                    up_to_event_index: None,
                    message: None,
                    target_version: Some("0.128.0"),
                },
                overwrite: false,
            },
        )
        .await;
        let forbidden_output = temp.path().join("invented-copilot.jsonl");
        let read_only_error = convert_native_session_file(
            &events_path,
            ConvertOutput::File(forbidden_output.clone()),
            ConvertNativeSessionOptions {
                prepare: PrepareConversionOptions {
                    read: NativeReadOptions::default(),
                    identity: &IdentityOverrides::default(),
                    lossy_fallback: None,
                    target_agent: SessionFileAgent::Copilot,
                    up_to_event_index: None,
                    message: None,
                    target_version: None,
                },
                overwrite: false,
            },
        )
        .await
        .expect_err("Copilot target conversion must remain read-only");
        log.append(format!(
            "events_path={}\ndiscovered={discovered:#?}\nsource_agent={:?}\nsession_id={}\nevents={:#?}\nconversion={conversion:#?}\nread_only_error={read_only_error:#}",
            events_path.display(),
            session.source_agent,
            session.timeline.session.session_id,
            session.events
        ))?;

        anyhow::ensure!(
            discovered.len() == 1
                && discovered[0].path == events_path
                && discovered[0].agent == SessionFileAgent::Copilot,
            "Copilot discovery did not select only events.jsonl: {discovered:#?}; {}",
            log.hint()
        );
        anyhow::ensure!(
            session.source_agent == SessionFileAgent::Copilot
                && session.timeline.agent_type == AgentType::Copilot
                && session.timeline.session.session_id == session_id
                && session.events.len() == 3
                && session.events[1].detected_at
                    == DateTime::parse_from_rfc3339("2026-08-16T10:00:01.000Z")?
                        .with_timezone(&Utc),
            "Copilot native reader lost identity, timestamps, or events: source={:?} id={} events={:#?}; {}",
            session.source_agent,
            session.timeline.session.session_id,
            session.events,
            log.hint()
        );
        let conversion = conversion
            .with_context(|| format!("convert Copilot source to Codex; {}", log.hint()))?;
        anyhow::ensure!(
            conversion.from == SessionFileAgent::Copilot
                && converted.is_file()
                && std::fs::read_to_string(&converted)?.contains("Copilot session inspected."),
            "Copilot read-side conversion did not use the parsed timeline; {}",
            log.hint()
        );
        anyhow::ensure!(
            read_only_error.to_string().contains("read-only native format")
                && !forbidden_output.exists(),
            "Copilot target path did not fail explicitly before writing: {read_only_error:#}; {}",
            log.hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// R2: a SQLite file, a non-JSON first line and a mostly unparseable file
    /// are refused by the sniff; a few bad lines are only counted.
    #[test]
    #[serial_test::parallel(env)]
    fn jsonl_sniff_refuses_sqlite_non_json_and_mostly_bad_input() {
        let temp = TempDir::new().expect("temp dir");
        let write = |name: &str, bytes: &[u8]| {
            let path = temp.path().join(name);
            std::fs::write(&path, bytes).expect("write fixture");
            path
        };
        let agent = SessionFileAgent::ClaudeCode;

        let sqlite = write("store.db", b"SQLite format 3\0rest of the header");
        let err = scan_jsonl_input(&sqlite, agent, &[]).expect_err("SQLite is refused");
        assert!(err.to_string().contains("is a SQLite database"), "{err:#}");

        let prose = write("prose.jsonl", b"\n   \nhello\n{}\n");
        let err = scan_jsonl_input(&prose, agent, &[]).expect_err("non-JSON first line is refused");
        assert!(
            err.to_string().contains("(line 3) is not a JSON object"),
            "{err:#}"
        );

        let array = write("array.jsonl", b"[1,2]\n{}\n");
        assert!(
            scan_jsonl_input(&array, agent, &[]).is_err(),
            "a JSON array is not an entry"
        );

        let mostly_bad = write("mostly-bad.jsonl", b"{}\nx\ny\n{}\nz\n");
        let err = scan_jsonl_input(&mostly_bad, agent, &[]).expect_err("3 of 5 bad is refused");
        assert!(
            err.to_string().contains("3 of 5 non-empty lines"),
            "{err:#}"
        );

        let half_bad = write("half-bad.jsonl", b"{}\nx\n{}\ny\n\n");
        assert_eq!(
            scan_jsonl_input(&half_bad, agent, &[]).expect("exactly half is not more than half"),
            JsonlScan {
                non_empty_lines: 4,
                bad_lines: 2
            }
        );
    }

    /// A file that starts with a UTF-8 byte order mark (Windows PowerShell
    /// 5.1 `Out-File` and `Set-Content -Encoding UTF8` write one,
    /// <https://learn.microsoft.com/powershell/module/microsoft.powershell.core/about/about_character_encoding>)
    /// is JSONL like any other; a BOM later in the file is a bad line.
    #[test]
    #[serial_test::parallel(env)]
    fn jsonl_sniff_reads_past_a_leading_bom_only() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("bom.jsonl");
        std::fs::write(&path, "\u{feff}{}\n{}\n\u{feff}{}\n{}\n").expect("write fixture");
        assert_eq!(
            scan_jsonl_input(&path, SessionFileAgent::ClaudeCode, &[])
                .expect("a leading BOM is not refused"),
            JsonlScan {
                non_empty_lines: 4,
                bad_lines: 1
            }
        );
    }

    /// R2: AntiGravity's sniff refusal points at what R1 accepts.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_sniff_refusal_names_the_accepted_transcripts() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("notes.txt");
        std::fs::write(&path, b"not a transcript\n").expect("write");
        let err = scan_jsonl_input(&path, SessionFileAgent::AntiGravity, &[]).expect_err("refused");
        let message = err.to_string();
        assert!(
            message.contains("transcript_full.jsonl") && message.contains("transcript.jsonl"),
            "{message}"
        );
    }

    /// R2: formats whose native store is SQLite are exempt from sniffing.
    #[test]
    #[serial_test::parallel(env)]
    fn sqlite_native_stores_are_exempt_from_jsonl_sniffing() {
        assert!(!reads_jsonl(
            SessionFileAgent::Opencode,
            Path::new("/x/.local/share/opencode/opencode.db")
        ));
        assert!(!reads_jsonl(
            SessionFileAgent::Opencode,
            Path::new("/x/storage/session/p/ses_1.json")
        ));
        assert!(!reads_jsonl(
            SessionFileAgent::Goose,
            Path::new("/x/goose/sessions/sessions.db")
        ));
        assert!(reads_jsonl(
            SessionFileAgent::Goose,
            Path::new("/x/goose/sessions/20250101_000000.jsonl")
        ));
        assert!(!reads_jsonl(
            SessionFileAgent::Zcode,
            Path::new("/x/.zcode/cli/db/db.sqlite")
        ));
        for agent in [
            SessionFileAgent::ClaudeCode,
            SessionFileAgent::Codex,
            SessionFileAgent::AntiGravity,
            SessionFileAgent::Copilot,
        ] {
            assert!(
                reads_jsonl(agent, Path::new("/x/conversations/a.db")),
                "{agent:?}"
            );
        }
    }

    /// FSA8 (m4's dry run, 2026-12-05): a ZCode store, which is always one
    /// SQLite database (`.zcode/cli/db/db.sqlite`), is read through the
    /// ZCode watcher, not sniffed as JSONL. Before the fix every ZCode store
    /// was refused as `sqlite-not-jsonl`, so `ah session import` reported
    /// each one `unconvertible`. The store holds a prompt and a reply in
    /// ZCode 0.18.0's shape (the columns and fields the watcher reads, as in
    /// `ah_agents::session_watchers::zcode`'s own fixture).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_zcode_store_is_read_through_its_watcher_not_sniffed_as_jsonl() -> Result<()> {
        let log = SessionFileTestLog::new("zcode-store-not-sniffed-as-jsonl")?;
        let temp = TempDir::new()?;
        let store = temp.path().join(".zcode/cli/db/db.sqlite");
        std::fs::create_dir_all(store.parent().expect("store directory"))?;
        let conn = rusqlite::Connection::open(&store)?;
        conn.execute_batch(
            r#"
            CREATE TABLE session (
                id text primary key, project_id text not null, parent_id text,
                slug text not null, directory text not null, title text not null,
                version text not null, time_created integer not null,
                time_updated integer not null);
            CREATE TABLE message (
                id text primary key, session_id text not null,
                time_created integer not null, time_updated integer not null,
                data text not null, sequence integer);
            CREATE TABLE part (
                id text primary key, message_id text not null, session_id text not null,
                time_created integer not null, time_updated integer not null,
                data text not null, sequence integer);
            INSERT INTO session VALUES ('ses_z', 'project', NULL, 'ses_z', '/workspace',
                'say ok', '0.18.0', 1000, 2000);
            INSERT INTO message VALUES ('msg_a', 'ses_z', 1001, 1001,
                '{"role":"user","semantics":{"kind":"user_prompt"}}', 0);
            INSERT INTO message VALUES ('msg_b', 'ses_z', 1002, 1002,
                '{"role":"assistant","parentID":"msg_a","modelId":"glm-5.3"}', 1);
            INSERT INTO part VALUES ('prt_a0', 'msg_a', 'ses_z', 1001, 1001,
                '{"type":"text","text":"say ok","time":{"start":1,"end":1}}', 0);
            INSERT INTO part VALUES ('prt_b0', 'msg_b', 'ses_z', 1002, 1002,
                '{"type":"step-start"}', 0);
            INSERT INTO part VALUES ('prt_b1', 'msg_b', 'ses_z', 1002, 1002,
                '{"type":"text","text":"ok","blockIndex":0,"time":{"start":2,"end":3}}', 1);
            INSERT INTO part VALUES ('prt_b2', 'msg_b', 'ses_z', 1002, 1002,
                '{"type":"step-finish","reason":"stop"}', 2);
            "#,
        )?;
        drop(conn);

        let session = read_native_session(
            &store,
            NativeReadOptions {
                source_agent: Some(SessionFileAgent::Zcode),
                ..NativeReadOptions::default()
            },
        )
        .await
        .with_context(|| format!("read the ZCode store; {}", log.hint()))?;
        log.append(format!("events={:#?}", session.events))?;
        assert_eq!(
            timeline_conversation(&session.timeline),
            vec!["user:say ok", "assistant:ok"],
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// FSA2m class M2: `ah session-file list` over an OpenCode data
    /// directory lists a session OpenCode's JSON-to-SQLite migration left in
    /// both places once, as the store that holds it, and keeps the JSON
    /// session no store holds. With `--agent opencode` it also leaves out the
    /// message and part files of the JSON storage, which are no sessions.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_listing_shows_each_session_once() -> Result<()> {
        let log = SessionFileTestLog::new("opencode-listing-dedup")?;
        let temp = TempDir::new()?;
        let data = temp.path().join(".local/share/opencode");
        let storage = data.join("storage");
        let write = |path: PathBuf, content: String| -> Result<PathBuf> {
            std::fs::create_dir_all(path.parent().context("parent")?)?;
            std::fs::write(&path, content)?;
            Ok(path)
        };
        for id in ["ses_A", "ses_J"] {
            write(
                storage.join("session/prj_1").join(format!("{id}.json")),
                serde_json::json!({"id": id, "version": "1.1.23", "projectID": "prj_1",
                    "directory": "/work/synthetic", "time": {"created": 1, "updated": 2}})
                .to_string(),
            )?;
            write(
                storage.join("message").join(id).join("msg_1.json"),
                "{}".into(),
            )?;
            write(storage.join("part/msg_1/prt_1.json"), "{}".into())?;
        }
        let store = data.join("opencode-stable.db");
        let conn = rusqlite::Connection::open(&store)?;
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             data TEXT NOT NULL, time_created INTEGER NOT NULL);
             INSERT INTO session VALUES ('ses_A', '/work/synthetic', 1, 2);
             INSERT INTO message VALUES ('msg_1', 'ses_A', '{}', 1);",
        )?;
        drop(conn);

        for agent in [None, Some(SessionFileAgent::Opencode)] {
            let inputs = resolve_session_inputs(
                &data,
                agent,
                &SessionSourceArgs::default(),
                InputScope::DiscoverDirectories,
            )?;
            let mut listed: Vec<_> = inputs
                .iter()
                .map(|input| input.path.strip_prefix(&data).unwrap_or(&input.path).to_path_buf())
                .collect();
            listed.sort();
            log.append(format!("agent={agent:?} listed={listed:#?}"))?;
            assert_eq!(
                listed,
                vec![
                    PathBuf::from("opencode-stable.db"),
                    PathBuf::from("storage/session/prj_1/ses_J.json"),
                ],
                "agent={agent:?}; {}",
                log.hint()
            );
        }
        Ok(())
    }

    /// R1: a logs directory with both transcripts is one conversation, listed
    /// under `transcript_full.jsonl`; one with only `transcript.jsonl` is
    /// listed as a lossy fallback.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_discovery_reports_each_conversation_once_preferring_the_full_transcript() {
        let temp = TempDir::new().expect("temp dir");
        let brain = temp.path().join(".gemini/antigravity-cli/brain");
        let both = brain.join("a/.system_generated/logs");
        let lossy = brain.join("b/.system_generated/logs");
        std::fs::create_dir_all(&both).expect("mkdir");
        std::fs::create_dir_all(&lossy).expect("mkdir");
        for file in ["transcript.jsonl", "transcript_full.jsonl"] {
            std::fs::write(both.join(file), "{}\n").expect("write");
        }
        std::fs::write(lossy.join("transcript.jsonl"), "{}\n").expect("write");

        for agent in [None, Some(SessionFileAgent::AntiGravity)] {
            let files = discover_session_files(temp.path(), agent).expect("discover");
            let summary = files
                .iter()
                .map(|file| {
                    (
                        file.path.file_name().unwrap().to_string_lossy().into_owned(),
                        file.lossy_fallback.is_some(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                summary,
                vec![
                    ("transcript_full.jsonl".to_string(), false),
                    ("transcript.jsonl".to_string(), true),
                ],
                "{agent:?}"
            );
        }
        let strict = discover_session_files_with(
            temp.path(),
            Some(SessionFileAgent::AntiGravity),
            &LazyAgyRoots::new(&[]),
            AgyResolveOptions { require_full: true },
            Some(MAX_DISCOVERY_FILES),
        );
        assert!(
            strict.is_err(),
            "--require-full refuses the lossy conversation"
        );
    }

    /// FSA2m M4/M5: a conversation with only a trajectory store is
    /// discovered as its store; one with a transcript and a store is listed
    /// once, as the transcript; and the copies of one conversation in the
    /// app's, the IDE's and the demo-mode backup's roots are listed once,
    /// from outside the backup (the most recently modified copy). Before the
    /// fix only `brain/` transcripts were listed.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_discovery_lists_store_only_conversations_once_across_roots() -> Result<()> {
        let log = SessionFileTestLog::new("agy-store-discovery-once-across-roots")?;
        let temp = TempDir::new().expect("temp dir");
        let gemini = temp.path().join(".gemini");
        let a = "0b0e2f8e-7777-4777-8777-0000000001a1";
        let b = "0b0e2f8e-7777-4777-8777-0000000001b1";
        let c = "0b0e2f8e-7777-4777-8777-0000000001c1";
        let touch = |path: PathBuf, age_secs: u64| {
            std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
            std::fs::write(&path, b"x").expect("write");
            let file = std::fs::File::options().write(true).open(&path).expect("open");
            file.set_modified(
                std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs),
            )
            .expect("set mtime");
            path
        };
        let a_db = touch(
            gemini.join("antigravity-cli/conversations").join(format!("{a}.db")),
            10,
        );
        let b_pb = touch(
            gemini.join("antigravity/conversations").join(format!("{b}.pb")),
            10,
        );
        touch(
            gemini.join("antigravity-ide/conversations").join(format!("{b}.pb")),
            20,
        );
        touch(
            gemini.join("antigravity-backup/conversations").join(format!("{b}.pb")),
            1,
        );
        touch(
            gemini.join("antigravity/conversations").join(format!("{c}.db")),
            10,
        );
        let c_transcript = touch(
            gemini
                .join("antigravity/brain")
                .join(c)
                .join(".system_generated/logs/transcript_full.jsonl"),
            10,
        );
        // Not conversations: the summary store and a staging file.
        touch(gemini.join("antigravity/conversation_summaries.db"), 10);
        touch(
            gemini.join("antigravity/conversations").join(format!("{b}.{a}.tmp")),
            10,
        );

        for agent in [None, Some(SessionFileAgent::AntiGravity)] {
            let files = discover_session_files(temp.path(), agent).expect("discover");
            let mut paths: Vec<PathBuf> = files
                .iter()
                .filter(|file| file.agent == SessionFileAgent::AntiGravity)
                .map(|file| file.path.clone())
                .collect();
            paths.sort();
            let mut expected = vec![
                canonical_or_self(&a_db),
                canonical_or_self(&b_pb),
                canonical_or_self(&c_transcript),
            ];
            expected.sort();
            log.append(format!("{agent:?}: {paths:#?}"))?;
            assert_eq!(paths, expected, "{agent:?}; {}", log.hint());
        }
        Ok(())
    }

    /// `--agent` restricts discovery to that agent's files, so a directory
    /// with only another agent's files yields nothing, and the convert error
    /// names what the agent accepts (T7).
    #[test]
    #[serial_test::parallel(env)]
    fn explicit_agent_discovery_excludes_other_agents_and_names_accepted_files() {
        let temp = TempDir::new().expect("temp dir");
        let codex = temp.path().join(".codex/sessions/2026/06/17/rollout-2026-06-17-x.jsonl");
        std::fs::create_dir_all(codex.parent().unwrap()).expect("mkdir");
        std::fs::write(&codex, "{}\n").expect("write");

        assert!(
            discover_session_files(temp.path(), Some(SessionFileAgent::AntiGravity))
                .expect("discover")
                .is_empty()
        );
        let codex_files =
            discover_session_files(temp.path(), Some(SessionFileAgent::Codex)).expect("discover");
        assert_eq!(
            codex_files.len(),
            1,
            "codex 0.128 rollout-*.jsonl names are accepted"
        );

        let message =
            no_session_files_error(temp.path(), Some(SessionFileAgent::AntiGravity)).to_string();
        assert!(
            message.contains("transcript_full.jsonl or transcript.jsonl under brain/<id>/"),
            "{message}"
        );
    }

    /// Tool results complete the call they belong to, so conversions keep
    /// tool output; AntiGravity's positional IDs pair the second call of a
    /// multi-call step with its result too.
    #[test]
    #[serial_test::parallel(env)]
    fn tool_results_complete_their_calls_in_the_timeline() {
        let event = |entry_type: SessionEntryType| {
            SessionFileEvent::new(
                uuid::Uuid::new_v4().to_string(),
                entry_type,
                0,
                AgentType::AntiGravity,
            )
        };
        let call = |id: &str| {
            event(SessionEntryType::ToolUse {
                tool_name: "view_file".to_string(),
                tool_id: Some(id.to_string()),
                args: serde_json::json!({}),
            })
        };
        let result = |id: &str, content: &str| {
            event(SessionEntryType::ToolResult {
                tool_id: id.to_string(),
                content: content.to_string(),
                is_error: false,
            })
        };
        let events = vec![
            // A call from an earlier step that never gets a result (a
            // command still running): it must not take a later result.
            call("agy:0:0"),
            call("agy:0:1"),
            result("agy:0:0", "zeroth output"),
            call("agy:2:0"),
            call("agy:2:1"),
            result("agy:2:0", "first output"),
            result("agy:3:0", "second output"),
        ];
        let results = |agent| {
            events_to_timeline_with_orphans(agent, &events)
                .0
                .events
                .into_iter()
                .map(|event| match event.kind {
                    ObservedEventKind::ToolExecution { result, .. } => result.content,
                    other => panic!("unexpected {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            results(SessionFileAgent::AntiGravity),
            vec!["zeroth output", "", "first output", "second output"]
        );
        // Formats with real call IDs never pair a result with another call:
        // the result with no call of its ID is kept apart, after the calls.
        assert_eq!(
            results(SessionFileAgent::ClaudeCode),
            vec!["zeroth output", "", "first output", "", "second output"]
        );
    }

    /// A result before its call waits for it; only as many results wait as
    /// there are calls ahead, so a duplicate result is unpaired instead of
    /// taking a later call's own result, and AntiGravity never waits.
    #[test]
    #[serial_test::parallel(env)]
    fn early_results_wait_only_for_calls_still_ahead() {
        let event = |entry_type: SessionEntryType| {
            SessionFileEvent::new(
                uuid::Uuid::new_v4().to_string(),
                entry_type,
                0,
                AgentType::ClaudeCode,
            )
        };
        let call = |id: &str| {
            event(SessionEntryType::ToolUse {
                tool_name: "Bash".to_string(),
                tool_id: Some(id.to_string()),
                args: serde_json::json!({}),
            })
        };
        let result = |id: &str, content: &str| {
            event(SessionEntryType::ToolResult {
                tool_id: id.to_string(),
                content: content.to_string(),
                is_error: false,
            })
        };
        let events = vec![
            result("toolu_a", "early a"),
            result("toolu_a", "duplicate a"),
            call("toolu_a"),
            call("toolu_b"),
            result("toolu_b", "b"),
        ];
        let timeline = |agent| {
            let (timeline, orphans) = events_to_timeline_with_orphans(agent, &events);
            let kinds = timeline
                .events
                .into_iter()
                .map(|event| match event.kind {
                    ObservedEventKind::ToolExecution {
                        ref tool_name,
                        ref result,
                        ..
                    } => (
                        tool_name.clone(),
                        event.kind.tool_result_call_id().map(str::to_string),
                        result.content.clone(),
                    ),
                    other => panic!("unexpected {other:?}"),
                })
                .collect::<Vec<_>>();
            (kinds, orphans)
        };
        let unpaired = |id: &str, content: &str| {
            (
                ah_core::UNNAMED_TOOL.to_string(),
                Some(id.to_string()),
                content.to_string(),
            )
        };
        let paired = |content: &str| ("Bash".to_string(), None, content.to_string());
        // The duplicate's call converts (later in the file), so it is a
        // further output of that call, named after it, not an orphan.
        let further = |id: &str, content: &str| {
            (
                "Bash".to_string(),
                Some(id.to_string()),
                content.to_string(),
            )
        };
        assert_eq!(
            timeline(SessionFileAgent::ClaudeCode),
            (
                vec![
                    further("toolu_a", "duplicate a"),
                    paired("early a"),
                    paired("b")
                ],
                vec![]
            )
        );
        assert_eq!(
            timeline(SessionFileAgent::AntiGravity),
            (
                vec![
                    unpaired("toolu_a", "early a"),
                    unpaired("toolu_a", "duplicate a"),
                    paired(""),
                    paired("b")
                ],
                vec![0, 1]
            )
        );
    }

    /// FSA2 round F: Codex's code mode writes each later output of a running
    /// `exec` cell (its `notify`) as one more `custom_tool_call_output` with
    /// the cell's call ID, after the first output already completed the
    /// call. Each such result is a further output of that call: it stays at
    /// its place, named after the call's tool and carrying its ID, and it is
    /// not an orphan, since its call converted. A result whose ID no call of
    /// the events has is still an orphan.
    #[test]
    #[serial_test::parallel(env)]
    fn f_further_results_of_a_converted_call_are_its_outputs() {
        let event = |entry_type: SessionEntryType| {
            SessionFileEvent::new(
                uuid::Uuid::new_v4().to_string(),
                entry_type,
                0,
                AgentType::Codex,
            )
        };
        let result = |id: &str, content: &str| {
            event(SessionEntryType::ToolResult {
                tool_id: id.to_string(),
                content: content.to_string(),
                is_error: false,
            })
        };
        let events = vec![
            event(SessionEntryType::ToolUse {
                tool_name: "exec".to_string(),
                tool_id: Some("call_cell".to_string()),
                args: serde_json::json!({"input": "cell"}),
            }),
            result("call_cell", "first output"),
            event(SessionEntryType::AgentMessage {
                content: "waiting".to_string(),
                is_thinking: false,
            }),
            result("call_cell", "notification 1"),
            result("call_cell", "notification 2"),
            result("call_elsewhere", "orphan"),
        ];
        let (timeline, orphans) = events_to_timeline_with_orphans(SessionFileAgent::Codex, &events);
        let kinds: Vec<_> = timeline
            .events
            .iter()
            .map(|event| match &event.kind {
                ObservedEventKind::ToolExecution {
                    tool_name, result, ..
                } => format!(
                    "{tool_name} {:?} {}",
                    event.kind.tool_result_call_id(),
                    result.content
                ),
                _ => "message".to_string(),
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "exec None first output",
                "message",
                "exec Some(\"call_cell\") notification 1",
                "exec Some(\"call_cell\") notification 2",
                &format!("{} Some(\"call_elsewhere\") orphan", ah_core::UNNAMED_TOOL),
            ]
        );
        assert_eq!(
            orphans,
            vec![5],
            "only the result without a call is an orphan"
        );
    }

    /// FSA2 round F: the import wrote every event as a block of its own and
    /// synced the file after each one, so a Codex rollout of ~400,000
    /// records (~1 GB) took longer than the audit's 600 s per session on a
    /// ZFS host and was counted as a timeout, its conversion unverified. A
    /// complete conversion is written in ordinary size-bounded blocks and
    /// synced once, at the end; every frame still reads back. (Since FSA3
    /// the import writes its frames through
    /// [`crate::session_import::write_frames_to_ahr`].)
    #[test]
    #[serial_test::parallel(env)]
    fn f_an_imported_timeline_is_written_in_batched_blocks() -> Result<()> {
        let frames: Vec<crate::session_import::ImportFrame> = (0..504u32)
            .map(|index| crate::session_import::ImportFrame {
                seq: index + 1,
                timestamp_ns: 1_000 + u64::from(index),
                kind_tag: EVENT_TAG_AGENT_MESSAGE,
                payload: serde_json::to_vec(&SessionEvent::thought(
                    format!("message {index}"),
                    None,
                    1,
                ))
                .expect("serialize a thought"),
            })
            .collect();
        let temp = TempDir::new()?;
        let output = temp.path().join("batched.ahr");
        crate::session_import::write_frames_to_ahr(&frames, &output)?;
        let mut reader = AhrReader::new(&output)?;
        let (mut blocks, mut events) = (0, 0);
        while let Some(block) = reader.read_next_block()? {
            blocks += 1;
            events += block.len();
        }
        assert_eq!(events, 504, "every event reads back");
        assert!(blocks <= 5, "{blocks} blocks for 504 small events");
        Ok(())
    }

    /// A result with an empty ID (a Gemini or Qwen call without an `id`)
    /// never waits for a later call: every call without an ID shares it, so
    /// the later call would take a result that is not its own and lose its
    /// own. The early result is kept apart; the later call keeps its result.
    #[test]
    #[serial_test::parallel(env)]
    fn results_without_an_id_never_wait() {
        let event = |entry_type: SessionEntryType| {
            SessionFileEvent::new(
                uuid::Uuid::new_v4().to_string(),
                entry_type,
                0,
                AgentType::Gemini,
            )
        };
        let events = vec![
            event(SessionEntryType::ToolResult {
                tool_id: String::new(),
                content: "unrelated".to_string(),
                is_error: false,
            }),
            event(SessionEntryType::ToolUse {
                tool_name: "run_shell_command".to_string(),
                tool_id: Some(String::new()),
                args: serde_json::json!({}),
            }),
            event(SessionEntryType::ToolResult {
                tool_id: String::new(),
                content: "own".to_string(),
                is_error: false,
            }),
        ];
        let (timeline, orphans) =
            events_to_timeline_with_orphans(SessionFileAgent::Gemini, &events);
        let kinds: Vec<_> = timeline
            .events
            .iter()
            .map(|event| match &event.kind {
                ObservedEventKind::ToolExecution {
                    tool_name, result, ..
                } => (tool_name.as_str(), result.content.as_str()),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            (kinds, orphans),
            (
                vec![
                    (ah_core::UNNAMED_TOOL, "unrelated"),
                    ("run_shell_command", "own")
                ],
                vec![0]
            )
        );
    }

    /// Read one of the synthetic class 8 fixtures in
    /// `tests/fixtures/claude-code/` as a Claude Code session.
    async fn read_claude_fixture(
        name: &str,
        log: &SessionFileTestLog,
    ) -> Result<NativeSessionRead> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code")
            .join(name);
        read_claude_file(&path, name, log).await
    }

    /// Read the file at `path` as a Claude Code session, logging what the
    /// read made of it; `name` labels the failure.
    async fn read_claude_file(
        path: &Path,
        name: &str,
        log: &SessionFileTestLog,
    ) -> Result<NativeSessionRead> {
        let session = read_native_session(
            path,
            NativeReadOptions {
                source_agent: Some(SessionFileAgent::ClaudeCode),
                ..NativeReadOptions::default()
            },
        )
        .await;
        match &session {
            Ok(session) => log.append(format!(
                "events={:#?}\ntimeline={:#?}\norphans={:?}\ncall outside the file={:?}",
                session.events,
                session.timeline.events,
                session.orphan_tool_results,
                session.results_with_call_outside_file
            ))?,
            Err(error) => log.append(format!("refused: {error:#}"))?,
        }
        session.with_context(|| format!("{name} refused; {}", log.hint()))
    }

    /// FSA1 class 8: a Claude Code tool result whose call comes LATER in the
    /// event stream pairs with it. The causal gate restores order only along
    /// `parentUuid`, and this result hangs from the prompt, not from the
    /// record that carries its call, so the reader hands the result over
    /// first. Before the fix the result completed no call (an orphan whose
    /// output was dropped) and the call kept an empty result.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn class8_a_call_later_in_the_file_pairs_with_its_result() -> Result<()> {
        let log = SessionFileTestLog::new("class8-call-later-in-the-file")?;
        let session = read_claude_fixture("tool-result-before-its-call.jsonl", &log).await?;

        assert!(
            session.orphan_tool_results.is_empty(),
            "the result pairs with the later call; {}",
            log.hint()
        );
        let tools: Vec<_> = session
            .timeline
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservedEventKind::ToolExecution {
                    tool_name, result, ..
                } => Some((tool_name.as_str(), result.content.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            vec![("Bash", "check passed")],
            "one execution, with its output; {}",
            log.hint()
        );
        Ok(())
    }

    /// FSA1 class 8: a Claude Code sub-agent (or forked) transcript opens
    /// with the result of a call its parent session made, so the call is in
    /// another file. The result is kept as a tool result without its call,
    /// carrying the call's ID for a reader to reconcile. Before the fix its
    /// output reached no event. Since FSA2m it also says that the call is
    /// outside this file, in the parent's record its
    /// `sourceToolAssistantUUID` names, and is no longer an orphan.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn class8_a_result_whose_call_is_in_another_file_is_kept() -> Result<()> {
        let log = SessionFileTestLog::new("class8-call-in-another-file")?;
        let session = read_claude_fixture("subagent-result-of-a-parent-call.jsonl", &log).await?;

        assert!(
            session.orphan_tool_results.is_empty(),
            "the call's record is named, so the result is no orphan; {}",
            log.hint()
        );
        assert_eq!(
            session.results_with_call_outside_file,
            vec![0],
            "the result says its call is outside the file; {}",
            log.hint()
        );
        assert_eq!(
            session
                .timeline
                .events
                .iter()
                .find_map(|event| event.kind.tool_result_call_outside_this_file()),
            Some("c8-parent-call-record"),
            "it names the parent's record that held the call; {}",
            log.hint()
        );
        let kept: Vec<_> = session
            .timeline
            .events
            .iter()
            .filter_map(|event| {
                let call = event.kind.tool_result_call_id()?;
                let ObservedEventKind::ToolExecution {
                    tool_name, result, ..
                } = &event.kind
                else {
                    return None;
                };
                Some((call, tool_name.as_str(), result.content.as_str()))
            })
            .collect();
        assert_eq!(
            kept,
            vec![("toolu_c8_parent", ah_core::UNNAMED_TOOL, "Fork started.")],
            "the output is kept with its call's ID; {}",
            log.hint()
        );
        let first_conversational = session
            .timeline
            .events
            .iter()
            .find(|event| !matches!(event.kind, ObservedEventKind::SessionInfo { .. }))
            .map(|event| &event.kind);
        assert!(
            first_conversational.is_some_and(|kind| kind.tool_result_call_id().is_some()),
            "the result keeps its place, before the answer; {}",
            log.hint()
        );
        Ok(())
    }

    /// FSA2m residual: a Claude Code sub-agent transcript holds a tool result
    /// whose call no file holds. The result names the assistant record that
    /// held the call (`sourceToolAssistantUUID`, also its `parentUuid`), and
    /// that record is not in the file: Claude Code removed it when it
    /// abandoned a streaming attempt, and the result of the call's tool was
    /// written after the removal. The result is kept at its place with its
    /// output and an explicit provenance, "call outside this file" and the
    /// record it names, and is no longer an unexplained orphan. Before the
    /// fix it was an orphan without provenance.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn fsa2m_a_result_whose_call_record_is_outside_the_file_says_so() -> Result<()> {
        let log = SessionFileTestLog::new("fsa2m-call-record-outside-the-file")?;
        let session =
            read_claude_fixture("subagent-result-of-a-retracted-call.jsonl", &log).await?;

        assert!(
            session.orphan_tool_results.is_empty(),
            "the result says where its call is, so it is no orphan: {:?}; {}",
            session.orphan_tool_results,
            log.hint()
        );
        let conversation = timeline_conversation(&session.timeline);
        assert_eq!(
            conversation,
            vec![
                "user:Check the demo build.",
                "Bash:ok:demo built",
                "unknown:failed:Demo tool interrupted.",
                "assistant:The demo builds.",
            ],
            "the result keeps its place and its output; {}",
            log.hint()
        );
        let provenance: Vec<serde_json::Value> = session
            .timeline
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservedEventKind::ToolExecution {
                    tool_name, args, ..
                } if tool_name == ah_core::UNNAMED_TOOL => Some(args.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            provenance,
            vec![serde_json::json!({
                (ah_core::TOOL_EXECUTION_ID_ARG): "toolu_retracted",
                (ah_core::TOOL_CALL_LOCATION_ARG): ah_core::CALL_OUTSIDE_THIS_FILE,
                (ah_core::TOOL_CALL_RECORD_ARG): "r-retracted-call",
            })],
            "the kept result names its call, where it is and the record that held it; {}",
            log.hint()
        );
        assert_eq!(
            session.results_with_call_outside_file,
            vec![3],
            "it is counted apart from the orphans; {}",
            log.hint()
        );
        Ok(())
    }

    /// FSA2m, the negative side of
    /// [`fsa2m_a_result_whose_call_record_is_outside_the_file_says_so`]:
    /// "call outside this file" is claimed only when the result names the
    /// record that held its call and that record is provably absent from
    /// the file. Each variant of the same synthetic sub-agent transcript
    /// leaves the result an orphan without provenance:
    /// - the result names no call record (no `sourceToolAssistantUUID`);
    /// - it names a record the file holds, whose `tool_use` is another call;
    /// - a line of the file is not JSON, so its records' IDs are not all
    ///   known;
    /// - the file's last line has no newline, so the same.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn fsa2m_a_result_whose_call_record_is_not_provably_absent_stays_an_orphan() -> Result<()>
    {
        let log = SessionFileTestLog::new("fsa2m-call-record-not-provably-absent")?;
        let fixture = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/claude-code/subagent-result-of-a-retracted-call.jsonl"),
        )?;
        let retracted = r#","sourceToolAssistantUUID":"r-retracted-call""#;
        anyhow::ensure!(
            fixture.matches(retracted).count() == 1,
            "the fixture names the retracted call record once; {}",
            log.hint()
        );
        let variants = [
            ("no call record named", fixture.replace(retracted, "")),
            (
                "a call record the file holds",
                fixture.replace(retracted, r#","sourceToolAssistantUUID":"r-call""#),
            ),
            (
                "a line that is not JSON",
                format!("{fixture}not a JSON record\n"),
            ),
            (
                "a last line without its newline",
                fixture.trim_end_matches('\n').to_string(),
            ),
        ];
        let temp = TempDir::new()?;
        for (index, (variant, content)) in variants.iter().enumerate() {
            let path = temp.path().join(format!("agent-variant-{index}.jsonl"));
            std::fs::write(&path, content)?;
            log.append(format!("variant: {variant}"))?;
            let session = read_claude_file(&path, variant, &log).await?;
            assert_eq!(
                session.orphan_tool_results,
                vec![3],
                "{variant}: the result is an orphan; {}",
                log.hint()
            );
            assert!(
                session.results_with_call_outside_file.is_empty(),
                "{variant}: no call outside the file is claimed; {}",
                log.hint()
            );
            assert!(
                session
                    .timeline
                    .events
                    .iter()
                    .all(|event| event.kind.tool_result_call_outside_this_file().is_none()),
                "{variant}: no kept result carries the provenance; {}",
                log.hint()
            );
        }
        Ok(())
    }

    /// FSA2w: a Claude Code 2.1.280 session that never got a prompt holds
    /// one each of `system/informational`, `agent-setting`, `cost-state`,
    /// `last-prompt`, `mode` and `permission-mode`. The read is an empty
    /// session (R2, FSA1 class 2), not a refusal; before `agent-setting`
    /// was a known Claude Code record type it was refused with "parsed no
    /// events" (`read:no-events` in the audit).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn fsa2w_a_metadata_only_transcript_with_an_agent_setting_is_an_empty_session()
    -> Result<()> {
        let log = SessionFileTestLog::new("fsa2w-metadata-only-agent-setting")?;
        let session = read_claude_fixture("metadata-only-agent-setting.jsonl", &log).await?;

        assert_eq!(
            session.events.len(),
            6,
            "every record is read; {}",
            log.hint()
        );
        assert_eq!(session.skipped_lines, 0, "{}", log.hint());
        assert!(
            timeline_conversation(&session.timeline).is_empty(),
            "nothing to convert; {}",
            log.hint()
        );
        assert_eq!(
            session.identity.metadata_session_id.as_deref(),
            Some("0b0e2f8e-9999-4999-8999-0000000000a1"),
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// The conversation of a timeline, one line per event: what a
    /// conversion keeps of each block. Session metadata is left out.
    fn timeline_conversation(timeline: &ObservedEventTimeline) -> Vec<String> {
        timeline
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservedEventKind::UserMessage { content } => Some(format!("user:{content}")),
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => Some(format!(
                    "{}:{content}",
                    if *is_thinking {
                        "thinking"
                    } else {
                        "assistant"
                    }
                )),
                ObservedEventKind::ToolExecution {
                    tool_name, result, ..
                } => Some(format!(
                    "{tool_name}:{}:{}",
                    if result.is_error { "failed" } else { "ok" },
                    result.content
                )),
                _ => None,
            })
            .collect()
    }

    /// FSA2 round C2: a Claude Code record holding several content blocks
    /// converts every block, in block order: the assistant record's thinking,
    /// text and both calls, and the user record's two results (the second a
    /// failure) and its text. Each result pairs with its own call. Before
    /// the fix the reader kept only the first call and the first result, and
    /// dropped the thinking and both texts.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn c2_every_block_of_a_multi_block_record_converts() -> Result<()> {
        let log = SessionFileTestLog::new("c2-multi-block-records")?;
        let session = read_claude_fixture("multi-block-records.jsonl", &log).await?;

        assert!(
            session.orphan_tool_results.is_empty(),
            "every result pairs with its call; {}",
            log.hint()
        );
        assert_eq!(
            timeline_conversation(&session.timeline),
            vec![
                "user:Compare the two files.",
                "thinking:Both files are needed.",
                "assistant:Reading both.",
                "Read:ok:alpha",
                "Read:failed:no such file",
                "user:Use the first one.",
                "assistant:Done.",
            ],
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// FSA2 round C2: the multi-block fixture converted by Agent Harbor's own
    /// Claude Code writer and read back keeps its conversation. The writer
    /// gives every block a record of its own and leaves out thinking, which
    /// it never writes; the calls keep their results and their failure.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn c2_multi_block_records_survive_a_claude_code_round_trip() -> Result<()> {
        let log = SessionFileTestLog::new("c2-multi-block-round-trip")?;
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code/multi-block-records.jsonl");
        let temp = TempDir::new()?;
        // Claude Code finds a session by its file stem, the session ID
        // `round_trip` names. It also names the working directory: the
        // fixture's recorded `/work/proj` is a Unix path, which is no local
        // directory on Windows, and Claude Code keys its sessions by one.
        let output = temp.path().join("0b0e2f8e-e0e0-4e0e-8e0e-0000000000e0.jsonl");
        let read_back = round_trip(
            &source,
            SessionFileAgent::ClaudeCode,
            SessionFileAgent::ClaudeCode,
            &output,
            &log,
        )
        .await?;

        assert!(read_back.orphan_tool_results.is_empty(), "{}", log.hint());
        assert_eq!(
            timeline_conversation(&read_back.timeline),
            vec![
                "user:Compare the two files.",
                "assistant:Reading both.",
                "Read:ok:alpha",
                "Read:failed:no such file",
                "user:Use the first one.",
                "assistant:Done.",
            ],
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// Convert `source` (read as `source_agent`) to `target_agent`'s format
    /// at `output`, then read the written session back.
    async fn round_trip(
        source: &Path,
        source_agent: SessionFileAgent,
        target_agent: SessionFileAgent,
        output: &Path,
        log: &SessionFileTestLog,
    ) -> Result<NativeSessionRead> {
        let identity = IdentityOverrides {
            allow_missing_cwd: true,
            session_id: Some("0b0e2f8e-e0e0-4e0e-8e0e-0000000000e0".to_string()),
            cwd: Some(PathBuf::from("/workspace/demo")),
        };
        convert_native_session_file(
            source,
            ConvertOutput::File(output.to_path_buf()),
            ConvertNativeSessionOptions {
                prepare: PrepareConversionOptions {
                    read: NativeReadOptions {
                        source_agent: Some(source_agent),
                        ..NativeReadOptions::default()
                    },
                    identity: &identity,
                    lossy_fallback: None,
                    target_agent,
                    up_to_event_index: None,
                    message: None,
                    target_version: None,
                },
                overwrite: false,
            },
        )
        .await
        .with_context(|| format!("convert; {}", log.hint()))?;
        log.append(format!("written={}", std::fs::read_to_string(output)?))?;
        read_native_session(
            output,
            NativeReadOptions {
                source_agent: Some(target_agent),
                ..NativeReadOptions::default()
            },
        )
        .await
        .with_context(|| format!("read back; {}", log.hint()))
    }

    /// FSA2 round E (FSA1 class 10): a prompt the user typed while a turn
    /// ran reaches the transcript as a `queued_command` attachment, not as a
    /// `user` record. It converts to a user message at its place in the
    /// thread, and survives a round trip through Agent Harbor's Claude Code
    /// writer. The queue's log converts to nothing, and the PR link beside it
    /// to session metadata, which is no conversation turn
    /// (`class10_a_pr_link_reaches_the_ahr_beside_the_sessions_identity`).
    /// Before this round the prompt was an `Unknown` event and was lost.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn class10_a_queued_prompt_converts_and_survives_a_round_trip() -> Result<()> {
        let log = SessionFileTestLog::new("class10-queued-command")?;
        let session = read_claude_fixture("queued-command.jsonl", &log).await?;
        let expected = vec![
            "user:Read the demo notes.",
            "Read:ok:demo notes",
            "user:Then list the tests.",
            "assistant:The notes are short; there are two tests.",
        ];
        assert_eq!(
            timeline_conversation(&session.timeline),
            expected,
            "{}",
            log.hint()
        );

        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code/queued-command.jsonl");
        let temp = TempDir::new()?;
        let output = temp.path().join("0b0e2f8e-e0e0-4e0e-8e0e-0000000000e0.jsonl");
        let read_back = round_trip(
            &source,
            SessionFileAgent::ClaudeCode,
            SessionFileAgent::ClaudeCode,
            &output,
            &log,
        )
        .await?;
        assert_eq!(
            timeline_conversation(&read_back.timeline),
            expected,
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// FSA2 round E review: a Claude Code `pr-link` record reaches the AHR
    /// as a metadata-only `SessionInfo` that carries the PR URL, and reading
    /// the AHR back keeps it. The session's identity is not displaced: the
    /// AHR still opens with the `SessionInfo` that names the session's ID
    /// and cwd (since FSA3, the import's first session-information frame,
    /// which holds what the first record states). Before the review the link was an
    /// `Unknown` event and the PR URL was in no AHR event; without the
    /// writer's rule, the link would have suppressed the identity header.
    ///
    /// The native writers write no `SessionInfo` (each format records its
    /// own header), so a conversion back to a Claude Code transcript does
    /// not carry the link; the AHR is the archive that keeps it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn class10_a_pr_link_reaches_the_ahr_beside_the_sessions_identity() -> Result<()> {
        let log = SessionFileTestLog::new("class10-pr-link-ahr")?;
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code/queued-command.jsonl");
        let temp = TempDir::new()?;
        let output = temp.path().join("imported.ahr");
        import_native_session_file_to_ahr(
            &source,
            Some(SessionFileAgent::ClaudeCode),
            Some(&output),
        )
        .await
        .with_context(|| format!("import; {}", log.hint()))?;
        let timeline = recorded_timeline(&output)?;
        log.append(format!("ahr timeline={timeline:#?}"))?;

        let session_infos: Vec<&ObservedEventKind> = timeline
            .events
            .iter()
            .map(|event| &event.kind)
            .filter(|kind| matches!(kind, ObservedEventKind::SessionInfo { .. }))
            .collect();
        // Since FSA3 the import writes session information whenever a record
        // reveals or changes a field (the model, say), so the count is not
        // two; what matters is that the identity comes first and the link is
        // there once, on a `SessionInfo` of its own.
        assert!(session_infos.len() >= 2, "{}", log.hint());
        assert!(
            session_infos
                .first()
                .is_some_and(|kind| kind.linked_pull_request_url().is_none()),
            "the identity is not displaced by the link; {}",
            log.hint()
        );
        assert!(
            matches!(
                timeline.events.first().map(|event| &event.kind),
                Some(ObservedEventKind::SessionInfo { session_id, cwd, .. })
                    if session_id == "00000000-0000-4000-8000-0000000000e2"
                        && cwd == "/workspace/demo"
            ),
            "the AHR opens with the session's identity; {}",
            log.hint()
        );
        assert_eq!(
            timeline.session.session_id,
            "00000000-0000-4000-8000-0000000000e2",
            "{}",
            log.hint()
        );
        assert_eq!(timeline.session.cwd, PathBuf::from("/workspace/demo"));
        let links: Vec<&str> =
            session_infos.iter().filter_map(|kind| kind.linked_pull_request_url()).collect();
        assert_eq!(
            links,
            vec!["https://example.invalid/demo/pull/7"],
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// FSA2 round E (FSA1 class 10): a Grok server-side web search
    /// (`backend_tool_call`) converts to the call and its result, the
    /// sources' URLs, and survives a round trip through Agent Harbor's Grok
    /// writer. The system prompt and the encrypted reasoning convert to
    /// nothing. Before this round the search was an `Unknown` event.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn class10_a_grok_backend_tool_call_converts_and_survives_a_round_trip() -> Result<()> {
        let log = SessionFileTestLog::new("class10-grok-backend-tool-call")?;
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/grok/backend-tool-call/chat_history.jsonl");
        let session = read_native_session(
            &source,
            NativeReadOptions {
                source_agent: Some(SessionFileAgent::Grok),
                ..NativeReadOptions::default()
            },
        )
        .await
        .with_context(|| format!("read; {}", log.hint()))?;
        log.append(format!("events={:#?}", session.events))?;
        let expected = vec![
            "user:Search the web for the demo project.",
            "web_search:ok:https://example.invalid/demo\nhttps://example.invalid/demo/docs",
            "assistant:The demo project has a website and docs.",
        ];
        assert_eq!(
            timeline_conversation(&session.timeline),
            expected,
            "{}",
            log.hint()
        );
        assert!(session.orphan_tool_results.is_empty(), "{}", log.hint());

        let temp = TempDir::new()?;
        let directory = temp.path().join("0b0e2f8e-e0e0-4e0e-8e0e-0000000000e0");
        std::fs::create_dir_all(&directory)?;
        let read_back = round_trip(
            &source,
            SessionFileAgent::Grok,
            SessionFileAgent::Grok,
            &directory.join("chat_history.jsonl"),
            &log,
        )
        .await?;
        assert_eq!(
            timeline_conversation(&read_back.timeline),
            expected,
            "{}",
            log.hint()
        );
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn explicit_agent_directory_discovery_ignores_unrelated_files() {
        let temp = TempDir::new().expect("temp dir");
        let session = temp.path().join("session.jsonl");
        let unrelated = temp.path().join("README.md");
        std::fs::write(&session, "{}\n").expect("session file");
        std::fs::write(&unrelated, "not a native session file").expect("unrelated file");

        let files = discover_session_files(temp.path(), Some(SessionFileAgent::ClaudeCode))
            .expect("discover");

        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, session);
        assert_eq!(files[0].agent, SessionFileAgent::ClaudeCode);
    }

    /// FSA2 round D, FSA1 class 9: discovery (`ah session-file list`, the
    /// audit, federated search) lists a workflow's sub-agent transcript but
    /// not the workflow tool's journal beside it, whether an agent is named
    /// or inferred from the path.
    #[test]
    #[serial_test::parallel(env)]
    fn class9_discovery_leaves_out_the_claude_workflow_journal() {
        let temp = TempDir::new().expect("temp dir");
        let projects = temp.path().join(".claude/projects");
        let workflow = projects
            .join("-w/0b0e2f8e-0000-4000-8000-000000000001/subagents/workflows/wf_0b0e2f8e-001");
        std::fs::create_dir_all(&workflow).expect("workflow dir");
        let transcript = workflow.join("agent-a0b0e2f8e.jsonl");
        std::fs::write(&transcript, "{\"type\":\"user\"}\n").expect("transcript");
        std::fs::write(workflow.join("journal.jsonl"), "{\"type\":\"launched\"}\n")
            .expect("journal");

        for agent in [None, Some(SessionFileAgent::ClaudeCode)] {
            let files = discover_session_files(&projects, agent).expect("discover");
            let paths: Vec<_> = files.iter().map(|file| file.path.clone()).collect();
            assert_eq!(paths, vec![transcript.clone()], "agent {agent:?}");
        }

        // A journal named explicitly is read as the agent named with it;
        // with no agent named, nothing infers one for it.
        let journal = workflow.join("journal.jsonl");
        let named = discover_session_files(&journal, Some(SessionFileAgent::ClaudeCode))
            .expect("discover the named journal");
        assert_eq!(
            named.iter().map(|file| file.path.clone()).collect::<Vec<_>>(),
            vec![journal.clone()]
        );
        assert!(discover_session_files(&journal, None).expect("discover").is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn convert_command_accepts_explicit_source_format_for_one_file() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join("source.jsonl");
        let output = temp.path().join("target.rollout.jsonl");

        let writer = ClaudeCodeSessionWriter::new("2.0.0".to_string());
        let timeline = sample_timeline(AgentType::ClaudeCode);
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate claude fixture");
        std::fs::write(&input, content.bytes).expect("write claude fixture");

        SessionFileConvertArgs {
            input: input.clone(),
            from: Some(SessionFileAgent::ClaudeCode),
            source: SessionSourceArgs::default(),
            to: SessionFileAgent::Codex,
            output: output.clone(),
            // The fixture's recorded cwd is fictional (R4).
            identity: SessionIdentityArgs {
                allow_missing_cwd: true,
                ..SessionIdentityArgs::default()
            },
            up_to_event_index: None,
            message: None,
            target_version: Some("0.128.0".to_string()),
            overwrite: false,
        }
        .run(false)
        .await
        .expect("convert via CLI args");

        let output_text = std::fs::read_to_string(output).expect("read output");
        assert!(output_text.contains("session_meta"));
        assert!(output_text.contains("I will inspect the repository."));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn summarizes_empty_ahr_file() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("empty.ahr");
        std::fs::write(&ahr, []).expect("empty ahr");

        let events = read_ahr_events(&ahr).expect("read empty ahr");
        let records = read_ahr_records(&ahr).expect("read empty raw records");
        let summary = summarize_ahr_file(&ahr, &events, &records);

        assert_eq!(summary.event_count, 0);
        assert_eq!(summary.raw_record_count, 0);
        assert_eq!(summary.total_data_bytes, 0);
        assert_eq!(summary.first_timestamp_ns, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn summarizes_raw_ahr_records_that_do_not_decode_to_events() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("raw-only/events.ahr");
        let mut writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create AHR");
        writer
            .append_record_sync(Record::Input(RecInput::new(10, b"secret".to_vec())))
            .expect("append input");
        writer
            .append_record_sync(Record::Mark(RecMark::new(20, 7, 8)))
            .expect("append mark");
        drop(writer);

        let events = read_ahr_events(&ahr).expect("read events");
        let records = read_ahr_records(&ahr).expect("read raw records");
        let summary = summarize_ahr_file(&ahr, &events, &records);

        assert_eq!(
            summary.event_count, 0,
            "raw input/mark records are intentionally not decoded as timeline events"
        );
        assert_eq!(summary.raw_record_count, 2);
        assert_eq!(summary.raw_input_bytes, 6);
        assert_eq!(summary.raw_record_type_counts.get("input"), Some(&1));
        assert_eq!(summary.raw_record_type_counts.get("mark"), Some(&1));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn raw_record_json_omits_input_and_output_payloads() {
        let input_record = Record::Input(RecInput::new(10, b"typed-secret".to_vec()));
        let data_record = Record::Data(RecData::new(20, 5, b"terminal output".to_vec()));

        let input_json = serde_json::to_value(ahr_raw_record_json((0, &input_record)))
            .expect("serialize input record");
        let data_json = serde_json::to_value(ahr_raw_record_json((1, &data_record)))
            .expect("serialize data record");

        assert_eq!(input_json["type"], "input");
        assert_eq!(input_json["byte_len"], "typed-secret".len());
        assert!(
            !input_json.to_string().contains("typed-secret"),
            "raw input bytes must not be emitted by the metadata view"
        );
        assert_eq!(data_json["type"], "data");
        assert_eq!(data_json["byte_len"], "terminal output".len());
        assert!(
            !data_json.to_string().contains("terminal output"),
            "raw PTY output bytes must not be emitted by the metadata view"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rejects_rest_recording_json_as_binary_ahr() {
        let temp = TempDir::new().expect("temp dir");
        let ahr_json = temp.path().join("recording.json");
        std::fs::write(&ahr_json, r#"{"format":"ahr-json","events":[]}"#)
            .expect("write json recording");

        let err = read_ahr_events(&ahr_json).expect_err("REST JSON must not parse as AHR");
        let message = format!("{err:#}");
        assert!(
            message.contains("looks like JSON, not a binary AHR recording"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("ah session recording --json"),
            "error should point to the mistaken REST recording source: {message}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn exports_binary_ahr_session_events_to_codex_session_file() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("recordings/session-abc/events.ahr");
        let mut writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create AHR");
        let events = [
            (
                EVENT_TAG_USER_MESSAGE,
                SessionEvent::user_input(
                    "Please inspect auth.".to_string(),
                    "text",
                    None,
                    None,
                    10,
                ),
            ),
            (
                EVENT_TAG_AGENT_MESSAGE,
                SessionEvent::thought("Checking credential handling.".to_string(), None, 20),
            ),
            (
                EVENT_TAG_TOOL_EXECUTION,
                SessionEvent::tool_use(
                    "Bash".to_string(),
                    serde_json::json!({"command": "rg token"}).to_string(),
                    "tool-1".to_string(),
                    SessionToolStatus::Started,
                    30,
                ),
            ),
            (
                EVENT_TAG_TOOL_EXECUTION,
                SessionEvent::tool_result(
                    "Bash".to_string(),
                    "token.rs".to_string(),
                    "tool-1".to_string(),
                    SessionToolStatus::Completed,
                    40,
                ),
            ),
        ];
        for (idx, (tag, event)) in events.into_iter().enumerate() {
            writer
                .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
                    1_700_000_000_000_000_000 + idx as u64,
                    idx as u32,
                    tag,
                    serde_json::to_vec(&event).expect("serialize event"),
                )))
                .expect("append event");
        }
        drop(writer);

        let output = temp.path().join("exported.rollout.jsonl");
        let result = export_ahr_to_native_session_file(
            &ahr,
            "codex",
            Some(&output),
            &IdentityOverrides::default(),
            Some("0.128.0"),
        )
        .await
        .expect("export AHR");

        assert_eq!(result.to, SessionFileAgent::Codex);
        // No SessionInfo: the path names `session-abc`, not a UUID, so Codex
        // gets a fresh one; no cwd is recorded, and none is invented.
        assert_eq!(
            result.identity.replaced_session_id.as_ref().map(|r| r.session_id.as_str()),
            Some("session-abc")
        );
        assert_eq!(result.cwd, None);
        // Four agent events, three timeline events: the result completes its
        // call (FSA7), so the call is written with its output.
        assert_eq!(result.input_events, 3);
        assert!(result.output_bytes > 0);
        let output_text = std::fs::read_to_string(output).expect("read exported session file");
        assert!(output_text.contains("session_meta"));
        assert!(output_text.contains("Please inspect auth."));
        assert!(output_text.contains("Checking credential handling."));
        assert!(output_text.contains("rg token"));
        assert!(output_text.contains("token.rs"));

        // Without an output, the file is `<session-id>.<ext>` next to the
        // recording (never `events.<ext>`), here for Claude Code with the
        // operator's ID and cwd.
        let session_id = uuid::Uuid::new_v4().to_string();
        let cwd = temp.path().to_path_buf();
        let result = export_ahr_to_native_session_file(
            &ahr,
            "claude-code",
            None,
            &IdentityOverrides {
                session_id: Some(session_id.clone()),
                cwd: Some(cwd.clone()),
                allow_missing_cwd: false,
            },
            Some("2.0.0"),
        )
        .await
        .expect("export AHR to the default output");
        let expected = ahr.with_file_name(format!("{session_id}.jsonl"));
        assert_eq!(result.output, expected);
        let text = std::fs::read_to_string(&expected).expect("read default export");
        assert!(text.contains(&session_id));
        assert!(!ahr.with_file_name("events.jsonl").exists());
        // Without --cwd, Claude Code (keyed by cwd) refuses rather than
        // using the process cwd.
        let err = export_ahr_to_native_session_file(
            &ahr,
            "claude-code",
            None,
            &IdentityOverrides::default(),
            Some("2.0.0"),
        )
        .await
        .expect_err("no recorded cwd for a cwd-keyed target");
        assert!(format!("{err:#}").contains("--cwd"), "{err:#}");
    }

    /// A tool call no result in the recording completes is dangling: the
    /// reader keeps it with the reserved "no result" marker, never as an
    /// empty success, and counts it; a call its result completes is not.
    /// Each writer then handles it as its agent's registry entry declares:
    /// Codex closes it with the `aborted` output Codex itself gives such a
    /// call, Claude Code (which drops one itself) leaves it out.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_call_without_its_result_is_dangling_never_an_empty_success() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("recordings/session-dangling/events.ahr");
        let mut writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create AHR");
        let call = |command: &str, id: &str, ts| {
            SessionEvent::tool_use(
                "Bash".to_string(),
                serde_json::json!({ "command": command }).to_string(),
                id.to_string(),
                SessionToolStatus::Started,
                ts,
            )
        };
        let events = [
            (
                EVENT_TAG_USER_MESSAGE,
                SessionEvent::user_input("Run both.".to_string(), "text", None, None, 10),
            ),
            (
                EVENT_TAG_TOOL_EXECUTION,
                call("echo completed-call", "tool-1", 20),
            ),
            (
                EVENT_TAG_TOOL_EXECUTION,
                SessionEvent::tool_result(
                    "Bash".to_string(),
                    "completed-output".to_string(),
                    "tool-1".to_string(),
                    SessionToolStatus::Completed,
                    30,
                ),
            ),
            (
                EVENT_TAG_TOOL_EXECUTION,
                call("echo dangling-call", "tool-2", 40),
            ),
        ];
        for (idx, (tag, event)) in events.into_iter().enumerate() {
            writer
                .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
                    1_700_000_000_000_000_000 + idx as u64,
                    idx as u32,
                    tag,
                    serde_json::to_vec(&event).expect("serialize event"),
                )))
                .expect("append event");
        }
        drop(writer);

        let events = read_ahr_events(&ahr).expect("read AHR");
        let (timeline, _, coverage) =
            ahr_events_to_timeline_with_coverage(&ahr, AgentType::Codex, &events)
                .expect("AHR to timeline");
        assert_eq!(coverage.paired_tool_results, 1, "{coverage:?}");
        assert_eq!(coverage.dangling_tool_calls, 1, "{coverage:?}");
        let results: Vec<(String, ah_core::ToolResult)> = timeline
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservedEventKind::ToolExecution { args, result, .. } => {
                    Some((args.to_string(), result.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 2, "{results:?}");
        assert!(results[0].0.contains("completed-call"));
        assert_eq!(
            results[0].1,
            ah_core::ToolResult::success("completed-output")
        );
        assert!(results[1].0.contains("dangling-call"));
        assert!(results[1].1.is_no_result(), "{:?}", results[1].1);
        assert!(
            results[1].1.is_error,
            "a dangling call never reads as a success"
        );

        // Codex: the call is written, answered by `aborted`.
        let codex = temp.path().join("dangling.rollout.jsonl");
        export_ahr_to_native_session_file(
            &ahr,
            "codex",
            Some(&codex),
            &IdentityOverrides::default(),
            Some("0.128.0"),
        )
        .await
        .expect("export to Codex");
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&codex)
            .expect("read the rollout")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect();
        let payloads: Vec<&serde_json::Value> = lines.iter().map(|line| &line["payload"]).collect();
        let call_id = payloads
            .iter()
            .find(|payload| {
                payload["type"] == "function_call"
                    && payload["arguments"].as_str().is_some_and(|a| a.contains("dangling-call"))
            })
            .and_then(|payload| payload["call_id"].as_str())
            .expect("the dangling call is written for Codex");
        let outputs: Vec<&serde_json::Value> = payloads
            .iter()
            .filter(|payload| {
                payload["type"] == "function_call_output" && payload["call_id"] == call_id
            })
            .copied()
            .collect();
        assert_eq!(outputs.len(), 1, "{outputs:?}");
        assert_eq!(
            outputs[0]["output"],
            ah_agents::CodexSessionWriter::ABORTED_CALL_OUTPUT
        );

        // Claude Code: the call is left out, the completed one is kept.
        let claude_session = uuid::Uuid::new_v4().to_string();
        let claude = temp.path().join(format!("{claude_session}.jsonl"));
        export_ahr_to_native_session_file(
            &ahr,
            "claude-code",
            Some(&claude),
            &IdentityOverrides {
                session_id: Some(claude_session.clone()),
                cwd: Some(temp.path().to_path_buf()),
                allow_missing_cwd: false,
            },
            Some("2.0.0"),
        )
        .await
        .expect("export to Claude Code");
        let text = std::fs::read_to_string(&claude).expect("read the transcript");
        assert!(text.contains("completed-output"), "{text}");
        assert!(!text.contains("dangling-call"), "{text}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn imports_native_codex_session_file_to_binary_ahr() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join("source.rollout.jsonl");
        let output = temp.path().join("imported/events.ahr");
        let timeline = sample_timeline(AgentType::Codex);
        let content = CodexSessionWriter::new("0.128.0".to_string())
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate codex fixture");
        // The fixture's session ID is not a UUID, so the rollout is stored
        // under a fresh thread UUID, which is what Codex (and the import) see.
        let thread_id = content.native_session_id.clone().expect("the rollout's thread id");
        std::fs::write(&input, content.bytes).expect("write codex session");

        let result =
            import_native_session_file_to_ahr(&input, Some(SessionFileAgent::Codex), Some(&output))
                .await
                .expect("import native session to AHR");

        assert_eq!(result.from, SessionFileAgent::Codex);
        assert_eq!(result.output, output);
        assert!(result.output_events >= timeline.len());
        assert!(result.output_bytes > 0);
        let events = read_ahr_events(&output).expect("read imported AHR events");
        assert_eq!(events.len(), result.output_events);
        let (imported_timeline, _) =
            ahr_events_to_timeline(&output, AgentType::Codex, &events).expect("AHR to timeline");
        assert_eq!(imported_timeline.session.session_id, thread_id);
        assert!(
            imported_timeline.events.iter().any(|event| matches!(
                &event.kind,
                ObservedEventKind::UserMessage { content }
                    if content.contains("Please inspect this repository")
            )),
            "imported AHR should preserve user prompts"
        );
        assert!(
            imported_timeline.events.iter().any(|event| matches!(
                &event.kind,
                ObservedEventKind::AgentMessage { content, .. }
                    if content.contains("I will inspect the repository.")
            )),
            "imported AHR should preserve agent messages"
        );
        assert!(
            imported_timeline.events.iter().any(|event| matches!(
                &event.kind,
                ObservedEventKind::ToolExecution { args, .. }
                    if args.to_string().contains("git status --short")
            )),
            "imported AHR should preserve tool executions"
        );

        let roundtrip_native = temp.path().join("roundtrip.rollout.jsonl");
        // The recorded cwd (`sample_timeline_cwd`) is fictional (R4).
        let roundtrip = export_ahr_to_native_session_file(
            &output,
            "codex",
            Some(&roundtrip_native),
            &IdentityOverrides {
                allow_missing_cwd: true,
                ..IdentityOverrides::default()
            },
            Some("0.128.0"),
        )
        .await
        .expect("export imported AHR");
        // Every frame but the native records carried raw and the account
        // handoff (frame 2, FM2 Spec Changes record 24) is a timeline event,
        // except a tool result, which completes its call's event (FSA7).
        let (_, _, coverage) =
            ahr_events_to_timeline_with_coverage(&output, AgentType::Codex, &events)
                .expect("coverage");
        assert!(
            coverage.paired_tool_results > 0,
            "the fixture's result pairs"
        );
        assert_eq!(result.stats.account_handoff_records, 1, "frame 2");
        assert_eq!(
            coverage.account_handoffs, 1,
            "read as the handoff, not a loss"
        );
        assert_eq!(
            roundtrip.input_events as u64,
            result.output_events as u64
                - result.stats.raw_records
                - result.stats.account_handoff_records
                - coverage.paired_tool_results as u64
        );
        let roundtrip_text = std::fs::read_to_string(roundtrip_native).expect("read roundtrip");
        assert!(roundtrip_text.contains("Please inspect this repository"));
        assert!(roundtrip_text.contains("I will inspect the repository."));
        assert!(roundtrip_text.contains("git status --short"));
    }

    /// Muse campaign M5: a Muse Code `session.jsonl` written by the real
    /// binary against the scenario LLM mock (the invented
    /// `crates/ah-agents/tests/fixtures/muse/1.4.8/tools/` fixture) is found
    /// by its path, imported to AHR with its session id, prompt, replies and
    /// the three tool calls paired with their results by the provider call
    /// id, and refused as an export target (Agent Harbor writes no Muse log).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn imports_native_muse_session_file_to_binary_ahr() {
        const SESSION_ID: &str = "01a17e1b-01ce-7591-a79c-b831c3a19db2";
        let temp = TempDir::new().expect("temp dir");
        let session_dir =
            temp.path().join(".local/share/muse/sessions/2026/10/27").join(SESSION_ID);
        std::fs::create_dir_all(&session_dir).expect("create the Muse session dir");
        let input = session_dir.join("session.jsonl");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../ah-agents/tests/fixtures/muse/1.4.8/tools/session.jsonl"),
            &input,
        )
        .expect("copy the Muse fixture");
        let output = temp.path().join("imported/muse.ahr");

        let result = import_native_session_file_to_ahr(&input, None, Some(&output))
            .await
            .expect("import the Muse session to AHR");
        assert_eq!(result.from, SessionFileAgent::Muse);
        let events = read_ahr_events(&output).expect("read imported AHR events");
        let (timeline, coverage) =
            ahr_events_to_timeline_with_coverage(&output, AgentType::Muse, &events)
                .map(|(timeline, _, coverage)| (timeline, coverage))
                .expect("AHR to timeline");
        assert_eq!(timeline.session.session_id, SESSION_ID);
        let user: Vec<_> = timeline
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservedEventKind::UserMessage { content } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            user,
            ["Read notes.txt and missing.txt, then write the code word to summary.txt"]
        );
        assert!(timeline.events.iter().any(|event| matches!(
            &event.kind,
            ObservedEventKind::AgentMessage { content, .. }
                if content == "The code word periwinkle is now in summary.txt."
        )));
        let tools: Vec<_> = timeline
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservedEventKind::ToolExecution {
                    tool_name, result, ..
                } => Some((tool_name.as_str(), result.is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            [
                ("read_file", false),
                ("read_file", true),
                ("write_file", false)
            ]
        );
        assert_eq!(coverage.paired_tool_results, 3, "{coverage:?}");
        assert_eq!(coverage.unpaired_tool_results, 0, "{coverage:?}");

        let refused = export_ahr_to_native_session_file(
            &output,
            "muse",
            Some(&temp.path().join("back.jsonl")),
            &IdentityOverrides::default(),
            None,
        )
        .await
        .expect_err("Agent Harbor writes no Muse session log");
        assert!(format!("{refused:#}").contains("read-only"), "{refused:#}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn import_native_session_refuses_to_overwrite_existing_ahr() {
        let temp = TempDir::new().expect("temp dir");
        let input = temp.path().join("source.rollout.jsonl");
        let output = temp.path().join("existing.ahr");
        let timeline = sample_timeline(AgentType::Codex);
        let content = CodexSessionWriter::new("0.128.0".to_string())
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate codex fixture");
        std::fs::write(&input, content.bytes).expect("write codex session");
        std::fs::write(&output, b"keep me").expect("write existing output");

        let err =
            import_native_session_file_to_ahr(&input, Some(SessionFileAgent::Codex), Some(&output))
                .await
                .expect_err("existing output must be rejected");
        let message = format!("{err:#}");
        assert!(
            message.contains("refusing to overwrite existing AHR output"),
            "unexpected error: {message}"
        );
        assert_eq!(
            std::fs::read(&output).expect("read existing output"),
            b"keep me"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn export_rejects_raw_ahr_without_native_timeline_events() {
        let temp = TempDir::new().expect("temp dir");
        let ahr = temp.path().join("recordings/raw-only/events.ahr");
        let mut writer = AhrWriter::create(&ahr, WriterConfig::default()).expect("create AHR");
        writer
            .append_record_sync(Record::Input(RecInput::new(10, b"typed command".to_vec())))
            .expect("append raw input");
        drop(writer);

        let output = temp.path().join("exported.rollout.jsonl");
        let err = export_ahr_to_native_session_file(
            &ahr,
            "codex",
            Some(&output),
            &IdentityOverrides::default(),
            None,
        )
        .await
        .expect_err("raw-only AHR must not silently export as an empty native session");
        let message = format!("{err:#}");

        assert!(
            message.contains("contains 1 raw AHR records but no native-agent timeline events"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("ah session-file inspect-ahr --raw-records"),
            "error should point at raw record inspection: {message}"
        );
        assert!(
            !output.exists(),
            "failed export must not create a misleading native session file"
        );
    }
}
