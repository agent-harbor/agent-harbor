// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session identity and working directory of a converted session, taken from
//! the source session, never from where the command runs.
//!
//! This implements R3, R4 and the identity part of R8 of
//! `specs/Native-Session-Migration.md`, as library code shared by
//! `ah session-file convert`, `ah session export` and `ah session migrate`:
//!
//! - **Session ID** (R3), in order: the operator's `--session-id`; the
//!   source's native metadata (OpenCode SQLite: the selected `session` row's
//!   `id`, see [`SourceIdentity::with_opencode_session`]); a per-agent path
//!   rule (AntiGravity: the `<id>` of `brain/<id>/` or
//!   `conversations/<id>.db`). A generic file stem such as
//!   `transcript_full` is never an ID ([`GENERIC_SESSION_FILE_STEMS`]). A
//!   target whose IDs have a required format ([`SessionIdFormat`]: UUIDs, or
//!   OpenCode's `ses_…`) keeps a source ID that fits and otherwise gets a
//!   fresh one in that format, reported as [`SessionIdSource::Generated`]
//!   together with the ID it replaced.
//! - **Working directory** (R4), in order: the operator's `--cwd`; the
//!   source's native metadata (AntiGravity: the workspace `file://` URIs in
//!   the conversation database, see [`crate::agy_session::metadata`];
//!   OpenCode SQLite: the selected `session` row's `directory`).
//!   Otherwise a target whose store is keyed by working directory gets an
//!   error naming `--cwd`. The process working directory is never consulted.
//!   Several recorded workspaces are an error that lists them (spellings of
//!   one directory, `C:/w/p` and `C:\w\p`, are one workspace); a directory
//!   that does not exist is an error unless `--allow-missing-cwd`. A recorded
//!   directory is absolute or relative by the OS form it was written in
//!   ([`ah_core::path_forms::is_absolute_in_any_form`]), not by the host's:
//!   a Windows `C:\…` read on Linux is an absolute directory that is missing
//!   there, not a relative one.
//! - **Fidelity** (R8): [`FidelityReport`] carries what the text and JSON
//!   results must always say.
//!
//! [`TargetIdentityRules::for_agent`] records, per target writer, the format
//! its IDs must have, whether the store is keyed by file stem, and how the
//! working directory is used.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use ah_core::AgentType;
use ah_core::path_forms;
use serde::Serialize;

use crate::agy_session::metadata::{AgyConversationMetadata, read_conversation_metadata};
use crate::agy_session::source as agy_source;
use crate::opencode_session::identifier as opencode_identifier;
use crate::session_watchers::{OpenCodeSqliteSession, SessionEntryType, SessionFileEvent};

/// File stems that name a kind of file, not a session. A session ID is never
/// taken from one of these (R3, trap T4).
pub const GENERIC_SESSION_FILE_STEMS: &[&str] = &[
    "chat",
    "chat_history",
    "conversation",
    "events",
    "history",
    "messages",
    "opencode",
    "opencode-stable",
    "rollout",
    "session",
    "sessions",
    "transcript",
    "transcript_full",
];

/// Is `stem` a generic file stem ([`GENERIC_SESSION_FILE_STEMS`])?
pub fn is_generic_file_stem(stem: &str) -> bool {
    GENERIC_SESSION_FILE_STEMS.contains(&stem.to_ascii_lowercase().as_str())
}

/// Is `value` a UUID (any version, any accepted spelling)?
pub fn is_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value.trim()).is_ok()
}

// ---------------------------------------------------------------------------
// Target rules
// ---------------------------------------------------------------------------

/// What a target accepts as a session ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionIdFormat {
    /// Any non-empty string.
    Any,
    /// A UUID: the agent generates UUIDs and resumes or looks sessions up by
    /// one.
    Uuid,
    /// An opencode session ID, `ses_<12 hex><14 base62>`. opencode refuses
    /// any session ID without the `ses` prefix (its `SessionID` schema is
    /// `isStartsWith("ses")`); see [`crate::opencode_session::identifier`].
    #[serde(rename = "opencode")]
    OpenCode,
}

impl SessionIdFormat {
    /// Does `id` fit this format?
    pub fn accepts(self, id: &str) -> bool {
        match self {
            SessionIdFormat::Any => true,
            SessionIdFormat::Uuid => is_uuid(id),
            SessionIdFormat::OpenCode => opencode_identifier::is_session_id(id),
        }
    }

    /// A fresh ID in this format, made the way the target agent makes one.
    /// `Any` targets get a v4 UUID.
    pub fn fresh(self) -> String {
        match self {
            SessionIdFormat::Any | SessionIdFormat::Uuid => uuid::Uuid::new_v4().to_string(),
            SessionIdFormat::OpenCode => opencode_identifier::new_session_id(),
        }
    }

    /// What a fresh ID is, for the text report: "fresh v4 UUID".
    fn fresh_description(self) -> &'static str {
        match self {
            SessionIdFormat::Any | SessionIdFormat::Uuid => "fresh v4 UUID",
            SessionIdFormat::OpenCode => "fresh opencode session ID",
        }
    }

    /// The format as a requirement, for messages: "UUIDs".
    fn requirement(self) -> &'static str {
        match self {
            SessionIdFormat::Any => "any non-empty string",
            SessionIdFormat::Uuid => "UUIDs",
            SessionIdFormat::OpenCode => "`ses_` followed by letters and digits",
        }
    }

    /// Why `id` does not fit, for the text report: "is not a UUID".
    fn misfit(self) -> &'static str {
        match self {
            SessionIdFormat::Any => "is empty",
            SessionIdFormat::Uuid => "is not a UUID",
            SessionIdFormat::OpenCode => "is not an opencode session ID (`ses_…`)",
        }
    }
}

/// How a target uses the working directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CwdUse {
    /// The store is keyed by it (Claude Code's `projects/<slug>/`): without
    /// one the session cannot be placed or found, so it is required.
    Keyed,
    /// It is written into the session, but sessions are not looked up by it.
    /// When the source has none, it is written empty and a warning says so.
    Recorded,
    /// The target's writer does not use it.
    Ignored,
}

/// The identity requirements of one target format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TargetIdentityRules {
    pub session_id_format: SessionIdFormat,
    /// The store finds a session by its file stem (`<session-id>.jsonl`), so a
    /// file named anything else is never found.
    pub keyed_by_file_stem: bool,
    pub cwd: CwdUse,
}

impl TargetIdentityRules {
    /// The rules for a target agent's session writer.
    ///
    /// - Claude Code: `~/.claude/projects/<slug(cwd)>/<sessionId>.jsonl`;
    ///   `claude --resume` takes a UUID.
    /// - Qwen Code: `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl`,
    ///   UUID session IDs (`qwen_session::session_writer`).
    /// - Gemini CLI: UUID `sessionId`; sessions are grouped by
    ///   `projectHash = sha256(cwd)`.
    /// - Codex: `session_meta.id` is a thread UUID, and `codex resume <id>`
    ///   finds the rollout by the UUID in its file name; sessions are listed
    ///   by date, the cwd is recorded.
    /// - Grok: `sessions/<url-encoded cwd>/…`; the writer has no session ID.
    /// - OpenCode: sessions belong to the project of their directory; session
    ///   IDs must start with `ses` (opencode's `SessionID` schema) and are
    ///   generated as `ses_<12 hex><14 base62>`.
    /// - Goose: `sessions.db` rows record `working_dir`; lookup is by ID.
    /// - Cursor: a read-only source (there is no Cursor writer); its ids are
    ///   whatever Cursor recorded (UUIDs), and the cwd is recorded.
    /// - VS Code Copilot Chat and Windsurf: read-only sources too; the session
    ///   id is the file stem (`chatSessions/<id>.json[l]`, `cascade/<id>.pb`),
    ///   and the workspace folder is recorded.
    /// - Zed: a read-only source; the thread id is the store's (a UUID), and
    ///   the first folder of the thread is recorded (a text thread records
    ///   none).
    /// - AntiGravity: conversation IDs are UUIDs; the transcript writer
    ///   records no working directory.
    /// - Muse: session ids are UUIDv7s (`sessions/<Y>/<M>/<D>/<id>/session.jsonl`,
    ///   keyed by the directory, not the file stem); `muse resume --last` is
    ///   scoped to the workspace, so the cwd is recorded. There is no Muse
    ///   writer until the Muse campaign's M5.
    pub fn for_agent(agent: &AgentType) -> Self {
        let rules = |session_id_format, keyed_by_file_stem, cwd| Self {
            session_id_format,
            keyed_by_file_stem,
            cwd,
        };
        match agent {
            AgentType::ClaudeCode | AgentType::Qwen => {
                rules(SessionIdFormat::Uuid, true, CwdUse::Keyed)
            }
            AgentType::Gemini => rules(SessionIdFormat::Uuid, false, CwdUse::Keyed),
            AgentType::Codex => rules(SessionIdFormat::Uuid, false, CwdUse::Recorded),
            AgentType::Grok => rules(SessionIdFormat::Any, false, CwdUse::Keyed),
            AgentType::OpenCode => rules(SessionIdFormat::OpenCode, false, CwdUse::Keyed),
            AgentType::AntiGravity => rules(SessionIdFormat::Uuid, false, CwdUse::Ignored),
            AgentType::Muse => rules(SessionIdFormat::Uuid, false, CwdUse::Recorded),
            // ZCode: `sess_<uuid>` ids in a SQLite store; `--resume` needs the
            // same cwd, so the cwd is recorded. No writer until ZCode M10.
            AgentType::Zcode
            // MiniMax Code: `mvs_<hex>` ids; `--session <id>` resumes from any
            // cwd in the same data dir. No writer until MiniMax Code M10.
            | AgentType::MinimaxCode
            | AgentType::Goose
            | AgentType::Copilot
            | AgentType::Cursor
            | AgentType::CopilotChat
            | AgentType::Windsurf
            | AgentType::Zed
            | AgentType::MockAgent
            | AgentType::Unknown(_) => rules(SessionIdFormat::Any, false, CwdUse::Recorded),
        }
    }
}

// ---------------------------------------------------------------------------
// Sources
// ---------------------------------------------------------------------------

/// Where the session ID came from (R8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionIdSource {
    /// `--session-id`.
    Flag,
    /// The source's native metadata.
    Metadata,
    /// The per-agent path rule.
    Path,
    /// A fresh ID in the target's format (a v4 UUID, or opencode's `ses_…`):
    /// the source had no usable ID, or its ID does not fit the target.
    Generated,
}

impl fmt::Display for SessionIdSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SessionIdSource::Flag => "flag",
            SessionIdSource::Metadata => "metadata",
            SessionIdSource::Path => "path",
            SessionIdSource::Generated => "generated",
        })
    }
}

/// Where the working directory came from (R8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CwdSource {
    /// `--cwd`.
    Flag,
    /// The source's native metadata.
    Metadata,
}

impl fmt::Display for CwdSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CwdSource::Flag => "flag",
            CwdSource::Metadata => "metadata",
        })
    }
}

/// What the source session says about its own identity, before any operator
/// override or target rule applies.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SourceIdentity {
    /// The session ID in the source's native metadata.
    pub metadata_session_id: Option<String>,
    /// The session ID by the per-agent path rule.
    pub path_session_id: Option<String>,
    /// The working directories the native metadata records (usually one).
    pub metadata_cwds: Vec<PathBuf>,
    /// Recorded workspaces that do not name a local directory (a non-`file`
    /// URI), kept for error messages.
    pub unusable_workspaces: Vec<String>,
    /// Problems reading the metadata (an unreadable database, say). They are
    /// reported, and the resolution falls through to the next source.
    pub warnings: Vec<String>,
}

impl SourceIdentity {
    /// The identity a parsed source session carries: `SessionHeader` entries
    /// (Codex, Copilot, Gemini, Goose), the `sessionId`/`cwd` keys of each
    /// line (Claude Code, Qwen), and the per-agent path rule for `path`.
    ///
    /// For a session that changes directory part-way, the first recorded
    /// working directory (the one the session started in) is used.
    pub fn from_session_events(
        agent: &AgentType,
        path: &Path,
        events: &[SessionFileEvent],
    ) -> Self {
        let mut identity = Self {
            path_session_id: path_session_id(agent, path),
            ..Self::default()
        };
        let reads_line_keys = matches!(agent, AgentType::ClaudeCode | AgentType::Qwen);
        for event in events {
            let (session_id, cwd) = match &event.entry_type {
                SessionEntryType::SessionHeader {
                    session_id, cwd, ..
                } => (Some(session_id.clone()), Some(cwd.clone())),
                _ if reads_line_keys => line_identity(event.raw_json.as_deref()),
                _ => (None, None),
            };
            if identity.metadata_session_id.is_none() {
                identity.metadata_session_id = session_id.filter(|id| !id.trim().is_empty());
            }
            if identity.metadata_cwds.is_empty() {
                if let Some(cwd) = cwd.filter(|cwd| !cwd.trim().is_empty()) {
                    identity.metadata_cwds.push(PathBuf::from(cwd));
                }
            }
        }
        // A Cursor agent transcript records no working directory; its project
        // directory and its tool calls' working directories name it
        // (`cursor_session::paths::transcript_cwd`).
        if *agent == AgentType::Cursor && identity.metadata_cwds.is_empty() {
            let working_directories = events.iter().filter_map(|event| match &event.entry_type {
                SessionEntryType::ToolUse { args, .. } => args
                    .get("working_directory")
                    .or_else(|| args.get("cwd"))
                    .and_then(serde_json::Value::as_str),
                _ => None,
            });
            if let Some((cwd, _)) =
                crate::cursor_session::paths::transcript_cwd(path, working_directories)
            {
                identity.metadata_cwds.push(cwd);
            }
        }
        identity
    }

    /// Add what an AntiGravity conversation database records: the
    /// conversation ID and every workspace. A database that cannot be read
    /// adds a warning instead.
    pub fn with_agy_database(mut self, database: &Path) -> Self {
        match read_conversation_metadata(database) {
            Ok(metadata) => self.merge_agy_metadata(metadata),
            Err(error) => self.warnings.push(error.to_string()),
        }
        self
    }

    /// Add the working directory AntiGravity's prompt history records for
    /// the conversation (R4), when the conversation database records none.
    ///
    /// A conversation database can name no workspace at all (no
    /// `CortexTrajectoryMetadata` field 1.1 or 7, and an empty project
    /// registry; two `antigravity-cli` conversations on eli-pc, FSA2w) while
    /// `agy`'s `history.jsonl` names one for every prompt of it
    /// ([`crate::agy_session::history`]). The history's entries for this
    /// conversation (by `conversationId`) are read from the data root of
    /// `conversation_path` (a transcript or a trajectory store) and, for
    /// another root, from the CLI's own; when they all name one directory,
    /// that is the working directory, in the form it was written (a Windows
    /// path stays one on every host, `ah_core::path_forms`). Entries that
    /// disagree name none, and a warning says so; so does a history that
    /// cannot be read.
    ///
    /// A database that recorded a workspace, usable or not, is not
    /// second-guessed: the history is only a fallback.
    pub fn with_agy_prompt_history(mut self, conversation_path: &Path) -> Self {
        use crate::agy_session::history::{
            HistoryWorkspace, conversation_workspace, history_files_for_data_root,
        };
        if !self.metadata_cwds.is_empty() || !self.unusable_workspaces.is_empty() {
            return self;
        }
        let Some(conversation_id) =
            self.metadata_session_id.clone().or_else(|| self.path_session_id.clone())
        else {
            return self;
        };
        let Some(data_root) = agy_source::data_root_of_conversation_path(conversation_path) else {
            return self;
        };
        let histories = history_files_for_data_root(&data_root);
        let described = || {
            histories
                .iter()
                .map(|file| file.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        match conversation_workspace(&histories, &conversation_id) {
            Ok(HistoryWorkspace::Unrecorded) => {}
            Ok(HistoryWorkspace::One(cwd)) => self.add_metadata_cwd(cwd),
            Ok(HistoryWorkspace::Ambiguous(workspaces)) => self.warnings.push(format!(
                "the conversation database records no workspace, and the prompt history ({}) \
                 records {} workspaces for conversation {conversation_id} that are not one \
                 absolute directory; no working directory is taken from it",
                described(),
                workspaces.len()
            )),
            Err(error) => self.warnings.push(format!(
                "cannot read the AntiGravity prompt history ({}): {error}",
                described()
            )),
        }
        self
    }

    /// Add what an OpenCode SQLite store's `session` row records for the
    /// session read from `store`: its `id` and `directory` (R3, R4). When the
    /// store holds several sessions, a warning says which one was taken.
    pub fn with_opencode_session(mut self, store: &Path, session: &OpenCodeSqliteSession) -> Self {
        let id = session.id.trim();
        if !id.is_empty() {
            // A store named after a session (`<ses_id>.db`, as ah writes it)
            // that disagrees with its row; opencode's own `opencode.db`
            // names no session, so it is not compared.
            if let Some(path_id) = &self.path_session_id {
                if opencode_identifier::is_session_id(path_id) && path_id != id {
                    self.warnings.push(format!(
                        "the store's session row names session {id}, but the path names \
                         {path_id}; using {id} from the session row"
                    ));
                }
            }
            self.metadata_session_id = Some(id.to_string());
        }
        if let Some(directory) = &session.directory {
            self.add_metadata_cwd(PathBuf::from(directory));
        }
        if session.session_count > 1 {
            self.warnings.push(format!(
                "{} holds {} sessions; using the most recently updated one, {}",
                store.display(),
                session.session_count,
                session.id
            ));
        }
        self
    }

    /// Record `cwd` unless it is a spelling of a working directory already
    /// recorded ([`path_forms::same_cwd`]): OpenCode writes a Windows
    /// directory as `C:/w/p`, a session header may say `C:\w\p`, and one
    /// directory is one workspace, not the "several workspaces" error.
    fn add_metadata_cwd(&mut self, cwd: PathBuf) {
        if !self.metadata_cwds.iter().any(|known| path_forms::same_cwd(known, &cwd)) {
            self.metadata_cwds.push(cwd);
        }
    }

    fn merge_agy_metadata(&mut self, metadata: AgyConversationMetadata) {
        if let Some(id) = metadata.conversation_id {
            if let Some(path_id) = &self.path_session_id {
                if *path_id != id {
                    self.warnings.push(format!(
                        "the conversation database names conversation {id}, but the path names \
                         {path_id}; using {id} from the database"
                    ));
                }
            }
            self.metadata_session_id = Some(id);
        }
        for workspace in metadata.workspaces {
            match workspace.path {
                Some(path) => self.add_metadata_cwd(path),
                None => self.unusable_workspaces.push(workspace.uri),
            }
        }
    }
}

/// The `sessionId` and `cwd` keys of one JSONL line.
fn line_identity(raw_json: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(value) = raw_json.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    else {
        return (None, None);
    };
    let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_string);
    (text("sessionId"), text("cwd"))
}

/// The session ID a source path names by the per-agent path rule (R3), never
/// a generic stem ([`GENERIC_SESSION_FILE_STEMS`]).
///
/// - AntiGravity: the `<id>` of `brain/<id>/` or `conversations/<id>.db`
///   ([`agy_source::conversation_id_from_path`]); else a UUID file stem.
/// - Codex: the UUID at the end of `rollout-<timestamp>-<uuid>`, or `<id>` of
///   `<id>.rollout.jsonl`.
/// - Copilot (`session-state/<id>/events.jsonl`) and AHR recordings
///   (`<session-id>/events.ahr`): the parent directory.
/// - Cursor: the `<id>` of `chats/<md5>/<id>/store.db`, or the stem of an
///   agent transcript; none for the IDE's `state.vscdb`.
/// - Gemini (`session-<timestamp>-<prefix>`) and Grok (`chat_history.jsonl`):
///   none; their IDs are only in the metadata.
/// - Others: the file stem, unless generic.
pub fn path_session_id(agent: &AgentType, path: &Path) -> Option<String> {
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
    let usable = |value: &str| {
        let value = value.trim();
        (!value.is_empty() && !is_generic_file_stem(value)).then(|| value.to_string())
    };
    let parent_name = || {
        path.parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .and_then(usable)
    };
    match agent {
        AgentType::AntiGravity => agy_source::conversation_id_from_path(path)
            .or_else(|| is_uuid(stem).then(|| stem.to_string())),
        AgentType::Codex => {
            if let Some(id) = stem.strip_suffix(".rollout") {
                return usable(id);
            }
            stem.len()
                .checked_sub(36)
                .and_then(|start| stem.get(start..))
                .filter(|tail| is_uuid(tail))
                .map(str::to_string)
                .or_else(|| usable(stem).filter(|_| !stem.starts_with("rollout-")))
        }
        AgentType::Copilot => parent_name(),
        // A CLI store's directory, a transcript's stem; the IDE store holds
        // many conversations and names none.
        AgentType::Cursor => crate::cursor_session::paths::conversation_id_from_path(path),
        AgentType::Gemini | AgentType::Grok => None,
        _ if stem == "events" && path.extension().is_some_and(|ext| ext == "ahr") => parent_name(),
        _ => usable(stem),
    }
}

/// [`path_session_id`] for an AHR recording (`<session-id>/events.ahr`).
pub fn ahr_path_session_id(path: &Path) -> Option<String> {
    path_session_id(&AgentType::Unknown("ahr".to_string()), path)
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/// The operator's overrides (`--session-id`, `--cwd`, `--allow-missing-cwd`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityOverrides {
    pub session_id: Option<String>,
    /// Used as given; a relative path is made absolute (it is the operator's
    /// explicit choice, not an implicit process-cwd default).
    pub cwd: Option<PathBuf>,
    pub allow_missing_cwd: bool,
}

/// A source ID a target could not keep because it does not fit the target's
/// [`SessionIdFormat`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplacedSessionId {
    pub session_id: String,
    pub source: SessionIdSource,
}

/// The identity a converted session is written with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedIdentity {
    pub session_id: String,
    pub session_id_source: SessionIdSource,
    /// Set when a fresh ID replaced a source ID that does not fit the target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced_session_id: Option<ReplacedSessionId>,
    /// The target's session-ID format, which a generated ID was made in.
    #[serde(skip)]
    pub session_id_format: SessionIdFormat,
    /// `None` when neither `--cwd` nor the source names one and the target
    /// does not require it; it is then written empty.
    pub cwd: Option<PathBuf>,
    pub cwd_source: Option<CwdSource>,
    /// `false` when the directory does not exist (only with
    /// `--allow-missing-cwd`, or for a target that ignores it).
    pub cwd_exists: bool,
    /// Things the operator should know: metadata that could not be read, a
    /// cwd written empty, a missing directory accepted.
    pub warnings: Vec<String>,
}

impl ResolvedIdentity {
    /// The working directory to write: the resolved one, or empty.
    pub fn cwd_or_empty(&self) -> PathBuf {
        self.cwd.clone().unwrap_or_default()
    }
}

/// Why no identity could be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("--session-id must not be empty")]
    EmptySessionIdFlag,

    #[error(
        "--session-id {session_id} {}, and {target} session IDs are {}",
        .format.misfit(),
        .format.requirement()
    )]
    SessionIdFlagMisfit {
        session_id: String,
        target: String,
        format: SessionIdFormat,
    },

    #[error(
        "the source session records no working directory{}, and {target} keys its sessions by \
         working directory; pass --cwd <dir> (the directory this command runs in is never used)",
        unusable_note(.unusable_workspaces)
    )]
    NoWorkingDirectory {
        target: String,
        unusable_workspaces: Vec<String>,
    },

    #[error(
        "the source session records {} workspaces: {}; pass --cwd <dir> to choose the working \
         directory",
        .workspaces.len(),
        display_paths(.workspaces)
    )]
    MultipleWorkspaces { workspaces: Vec<PathBuf> },

    #[error(
        "the working directory {} (from {source_name}) does not exist; recreate it, pass \
         --cwd <dir>, or pass --allow-missing-cwd to keep it",
        .cwd.display()
    )]
    MissingWorkingDirectory { cwd: PathBuf, source_name: String },

    #[error(
        "{} is named {stem}, but {target} finds a session by its file stem, which must be the \
         session ID {session_id}; name the file {session_id}.{extension}, pass --output <dir> \
         to have it named so, or pass --session-id {stem} if {stem} is the ID you want",
        .output.display()
    )]
    StemMismatch {
        output: PathBuf,
        stem: String,
        session_id: String,
        extension: String,
        target: String,
    },
}

fn unusable_note(unusable: &[String]) -> String {
    if unusable.is_empty() {
        String::new()
    } else {
        format!(
            " as an absolute local directory (recorded, but unusable: {})",
            unusable.join(", ")
        )
    }
}

fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Resolve the session ID and working directory a converted session gets
/// (R3, R4); see the module docs for the precedence. `target` names the
/// target in messages.
// `IdentityError::StemMismatch` carries a `PathBuf` and four `String`s. That
// stays under clippy's 128-byte `result_large_err` limit on Unix, but a
// Windows `PathBuf` is wider and tips it over, failing `-D warnings` there only.
#[cfg_attr(windows, allow(clippy::result_large_err))]
pub fn resolve_identity(
    source: &SourceIdentity,
    overrides: &IdentityOverrides,
    rules: TargetIdentityRules,
    target: &str,
) -> Result<ResolvedIdentity, IdentityError> {
    let mut warnings = source.warnings.clone();

    // R3: session ID.
    let (session_id, session_id_source, replaced_session_id) = match &overrides.session_id {
        Some(flag) => {
            let flag = flag.trim();
            if flag.is_empty() {
                return Err(IdentityError::EmptySessionIdFlag);
            }
            // The operator named this ID explicitly, so a misfit is an error
            // rather than a silent replacement: the operator would then try
            // to resume an ID that was never written.
            if !rules.session_id_format.accepts(flag) {
                return Err(IdentityError::SessionIdFlagMisfit {
                    session_id: flag.to_string(),
                    target: target.to_string(),
                    format: rules.session_id_format,
                });
            }
            (flag.to_string(), SessionIdSource::Flag, None)
        }
        None => {
            // An unusable (empty or generic) metadata ID falls through to the
            // path rule rather than skipping it.
            let usable = |id: &Option<String>, from| {
                id.as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty() && !is_generic_file_stem(id))
                    .map(|id| (id.to_string(), from))
            };
            let candidate = usable(&source.metadata_session_id, SessionIdSource::Metadata)
                .or_else(|| usable(&source.path_session_id, SessionIdSource::Path));
            match candidate {
                Some((id, from)) if rules.session_id_format.accepts(&id) => (id, from, None),
                Some((id, from)) => (
                    rules.session_id_format.fresh(),
                    SessionIdSource::Generated,
                    Some(ReplacedSessionId {
                        session_id: id,
                        source: from,
                    }),
                ),
                None => (
                    rules.session_id_format.fresh(),
                    SessionIdSource::Generated,
                    None,
                ),
            }
        }
    };

    // R4: working directory. The process cwd is never a candidate: a
    // relative recorded cwd would be resolved against it, so it is unusable.
    // A recorded cwd is absolute by the form it was written in, not by this
    // host's: a session is converted wherever it is imported or resumed
    // (Fleet-Session-Archive.md), so `C:\w` read on Linux and `/home/u` read
    // on Windows are absolute directories that may be missing here, not
    // relative ones.
    let (absolute_cwds, relative_cwds): (Vec<PathBuf>, Vec<PathBuf>) = source
        .metadata_cwds
        .iter()
        .cloned()
        .partition(|cwd| path_forms::is_absolute_in_any_form(cwd));
    let (cwd, cwd_source) = match &overrides.cwd {
        Some(flag) => (
            Some(std::path::absolute(flag).unwrap_or_else(|_| flag.clone())),
            Some(CwdSource::Flag),
        ),
        None => match absolute_cwds.as_slice() {
            [] => {
                if rules.cwd == CwdUse::Keyed {
                    let mut unusable_workspaces = source.unusable_workspaces.clone();
                    unusable_workspaces
                        .extend(relative_cwds.iter().map(|cwd| cwd.display().to_string()));
                    return Err(IdentityError::NoWorkingDirectory {
                        target: target.to_string(),
                        unusable_workspaces,
                    });
                }
                for relative in &relative_cwds {
                    warnings.push(format!(
                        "the source records the relative working directory {}, which is not used",
                        relative.display()
                    ));
                }
                (None, None)
            }
            [only] => (Some(only.clone()), Some(CwdSource::Metadata)),
            several => {
                if rules.cwd == CwdUse::Ignored {
                    (None, None)
                } else {
                    return Err(IdentityError::MultipleWorkspaces {
                        workspaces: several.to_vec(),
                    });
                }
            }
        },
    };
    // A directory absolute only in another OS's form (`C:\w` read on Linux,
    // `/home/u` read on Windows) is missing on this host: `Path::is_dir`
    // would resolve it against the process cwd (or, on Windows, the current
    // drive), which is never used implicitly.
    let cwd_exists = cwd.as_deref().is_some_and(|dir| dir.is_absolute() && dir.is_dir());
    if let (Some(dir), Some(from)) = (&cwd, cwd_source) {
        if !cwd_exists && rules.cwd != CwdUse::Ignored {
            if !overrides.allow_missing_cwd {
                return Err(IdentityError::MissingWorkingDirectory {
                    cwd: dir.clone(),
                    source_name: match from {
                        CwdSource::Flag => "--cwd".to_string(),
                        CwdSource::Metadata => "the source session's metadata".to_string(),
                    },
                });
            }
            warnings.push(format!(
                "the working directory {} does not exist (kept because of --allow-missing-cwd)",
                dir.display()
            ));
        }
    }
    if cwd.is_none() && rules.cwd == CwdUse::Recorded {
        warnings.push(format!(
            "the source session records no working directory, so the {target} session is written \
             with an empty one; pass --cwd <dir> to set it"
        ));
    }

    Ok(ResolvedIdentity {
        session_id,
        session_id_source,
        replaced_session_id,
        session_id_format: rules.session_id_format,
        cwd,
        cwd_source,
        cwd_exists,
        warnings,
    })
}

/// `<session-id>.<extension>`: the file name for a directory output (R3).
pub fn output_file_name(session_id: &str, extension: &str) -> String {
    format!("{session_id}.{extension}")
}

/// Refuse an explicit output file a stem-keyed target would never find (R3):
/// its name must be [`output_file_name`] of the session ID.
// `IdentityError::StemMismatch` carries a `PathBuf` and four `String`s. That
// stays under clippy's 128-byte `result_large_err` limit on Unix, but a
// Windows `PathBuf` is wider and tips it over, failing `-D warnings` there only.
#[cfg_attr(windows, allow(clippy::result_large_err))]
pub fn check_output_file_name(
    output: &Path,
    session_id: &str,
    extension: &str,
    rules: TargetIdentityRules,
    target: &str,
) -> Result<(), IdentityError> {
    if !rules.keyed_by_file_stem {
        return Ok(());
    }
    let name = output.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    if name == output_file_name(session_id, extension) {
        return Ok(());
    }
    let stem = name.strip_suffix(&format!(".{extension}")).unwrap_or(name).to_string();
    Err(IdentityError::StemMismatch {
        output: output.to_path_buf(),
        stem,
        session_id: session_id.to_string(),
        extension: extension.to_string(),
        target: target.to_string(),
    })
}

// ---------------------------------------------------------------------------
// Fidelity report (R8)
// ---------------------------------------------------------------------------

/// The note R8 requires: tool calls keep the source agent's tool names.
pub const TOOL_NAMES_NOTE: &str = "tool calls keep the source agent's tool names; they are not \
     mapped to the target agent's tools";

/// How many distinct source tool names a report lists.
const TOOL_NAME_SAMPLE: usize = 8;

/// One item of still-active scheduled or background work in the source (R7);
/// see [`crate::session_live_state`].
pub use crate::session_live_state::LiveStateItem;

/// What a conversion's text and JSON results always say about its fidelity
/// (R8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FidelityReport {
    /// Native entries the parser produced.
    pub parsed_entry_count: usize,
    /// Timeline events written to the target (tool results fold into their
    /// calls, so this can be lower than `parsed_entry_count`).
    pub parsed_event_count: usize,
    /// Non-empty input lines that failed to parse and were skipped.
    pub skipped_line_count: usize,
    /// The input is a lossy transcript (AntiGravity `transcript.jsonl`).
    pub lossy_input: bool,
    pub session_id_source: SessionIdSource,
    pub cwd_source: Option<CwdSource>,
    /// Always `"source"`: see [`TOOL_NAMES_NOTE`].
    pub tool_names: &'static str,
    pub tool_names_note: &'static str,
    /// Distinct tool names in the session, as the source wrote them (sorted,
    /// at most a few).
    pub source_tool_names: Vec<String>,
    /// Still-active scheduled and background work (R7), with each item's
    /// disposition for the target. `None` means it was **not checked** (no
    /// extractor exists for the source agent, or extraction failed with a
    /// warning); an empty list means "checked, nothing live". The caller
    /// fills it: [`FidelityReport::new`] leaves it `None`.
    pub live_state: Option<Vec<LiveStateItem>>,
}

impl FidelityReport {
    /// A report for `identity`, with the counts and tool names of the
    /// session. `live_state` starts as `None` (not checked); a caller with a
    /// live-state extractor for the source sets it.
    pub fn new<'a>(
        identity: &ResolvedIdentity,
        parsed_entry_count: usize,
        parsed_event_count: usize,
        skipped_line_count: usize,
        lossy_input: bool,
        tool_names: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let distinct: BTreeSet<&str> = tool_names.into_iter().collect();
        Self {
            parsed_entry_count,
            parsed_event_count,
            skipped_line_count,
            lossy_input,
            session_id_source: identity.session_id_source,
            cwd_source: identity.cwd_source,
            tool_names: "source",
            tool_names_note: TOOL_NAMES_NOTE,
            source_tool_names: distinct
                .into_iter()
                .take(TOOL_NAME_SAMPLE)
                .map(str::to_string)
                .collect(),
            live_state: None,
        }
    }
}

/// The human-readable report of an identity and its fidelity: indented
/// `Label: value` lines, one fact per line.
pub fn format_identity_report(identity: &ResolvedIdentity, fidelity: &FidelityReport) -> String {
    let mut out = String::new();
    let mut line = |label: &str, value: String| {
        out.push_str(&format!("  {label:<13}{value}\n"));
    };
    let id_note = match (&identity.session_id_source, &identity.replaced_session_id) {
        (SessionIdSource::Generated, Some(replaced)) => format!(
            "{}; the source ID {} (from {}) {}",
            identity.session_id_format.fresh_description(),
            replaced.session_id,
            replaced.source,
            identity.session_id_format.misfit()
        ),
        (SessionIdSource::Generated, None) => format!(
            "{}; the source names no session ID",
            identity.session_id_format.fresh_description()
        ),
        (from, _) => format!("from {from}"),
    };
    line(
        "Session ID:",
        format!("{} ({id_note})", identity.session_id),
    );
    line(
        "CWD:",
        match (&identity.cwd, identity.cwd_source) {
            (Some(cwd), Some(from)) => format!(
                "{} (from {from}{})",
                cwd.display(),
                if identity.cwd_exists {
                    ""
                } else {
                    "; does not exist"
                }
            ),
            _ => "(none recorded)".to_string(),
        },
    );
    line(
        "Events:",
        format!(
            "{} parsed entries, {} events written, {} line(s) skipped",
            fidelity.parsed_entry_count, fidelity.parsed_event_count, fidelity.skipped_line_count
        ),
    );
    line(
        "Lossy input:",
        if fidelity.lossy_input { "yes" } else { "no" }.to_string(),
    );
    let names = if fidelity.source_tool_names.is_empty() {
        String::new()
    } else {
        format!(" ({})", fidelity.source_tool_names.join(", "))
    };
    line("Tool names:", format!("{TOOL_NAMES_NOTE}{names}"));
    let (summary, items) =
        crate::session_live_state::format_live_state(fidelity.live_state.as_deref());
    line("Live state:", summary);
    for item in items {
        out.push_str(&format!("    {item}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID_A: &str = "0f3c2a4e-1111-4b22-8c33-444455556666";
    const UUID_B: &str = "9a8b7c6d-2222-4e33-9f44-555566667777";

    fn claude() -> TargetIdentityRules {
        TargetIdentityRules::for_agent(&AgentType::ClaudeCode)
    }

    fn source(metadata: Option<&str>, path: Option<&str>, cwds: &[&Path]) -> SourceIdentity {
        SourceIdentity {
            metadata_session_id: metadata.map(str::to_string),
            path_session_id: path.map(str::to_string),
            metadata_cwds: cwds.iter().map(|cwd| cwd.to_path_buf()).collect(),
            ..SourceIdentity::default()
        }
    }

    fn existing_dir() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let dir = dunce::canonicalize(temp.path()).unwrap();
        (temp, dir)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_id_precedence_is_flag_then_metadata_then_path() {
        let (_temp, dir) = existing_dir();
        let src = source(Some(UUID_A), Some(UUID_B), &[&dir]);
        let resolve = |overrides: &IdentityOverrides, src: &SourceIdentity| {
            resolve_identity(src, overrides, claude(), "claude-code").unwrap()
        };
        let flag = resolve(
            &IdentityOverrides {
                session_id: Some(UUID_B.into()),
                ..Default::default()
            },
            &src,
        );
        assert_eq!(
            (flag.session_id.as_str(), flag.session_id_source),
            (UUID_B, SessionIdSource::Flag)
        );
        let metadata = resolve(&IdentityOverrides::default(), &src);
        assert_eq!(
            (metadata.session_id.as_str(), metadata.session_id_source),
            (UUID_A, SessionIdSource::Metadata)
        );
        let path = resolve(
            &IdentityOverrides::default(),
            &source(None, Some(UUID_B), &[&dir]),
        );
        assert_eq!(
            (path.session_id.as_str(), path.session_id_source),
            (UUID_B, SessionIdSource::Path)
        );
        // A generic metadata ID falls through to the path rule.
        let generic_metadata = resolve(
            &IdentityOverrides::default(),
            &source(Some("session"), Some(UUID_B), &[&dir]),
        );
        assert_eq!(
            (
                generic_metadata.session_id.as_str(),
                generic_metadata.session_id_source
            ),
            (UUID_B, SessionIdSource::Path)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn uuid_targets_replace_a_non_uuid_source_id_and_say_so() {
        let (_temp, dir) = existing_dir();
        let resolved = resolve_identity(
            &source(None, Some("conv-0001"), &[&dir]),
            &IdentityOverrides::default(),
            claude(),
            "claude-code",
        )
        .unwrap();
        assert_eq!(resolved.session_id_source, SessionIdSource::Generated);
        let parsed = uuid::Uuid::parse_str(&resolved.session_id).unwrap();
        assert_eq!(parsed.get_version_num(), 4);
        assert_eq!(
            resolved.replaced_session_id,
            Some(ReplacedSessionId {
                session_id: "conv-0001".into(),
                source: SessionIdSource::Path,
            })
        );
        // A target that takes any ID keeps it.
        let goose = resolve_identity(
            &source(None, Some("conv-0001"), &[&dir]),
            &IdentityOverrides::default(),
            TargetIdentityRules::for_agent(&AgentType::Goose),
            "goose",
        )
        .unwrap();
        assert_eq!(goose.session_id, "conv-0001");
        // A non-UUID --session-id for a UUID target is refused.
        let err = resolve_identity(
            &source(None, None, &[&dir]),
            &IdentityOverrides {
                session_id: Some("my-name".into()),
                ..Default::default()
            },
            claude(),
            "claude-code",
        )
        .unwrap_err();
        assert!(
            matches!(err, IdentityError::SessionIdFlagMisfit { .. }),
            "{err}"
        );
    }

    /// OpenCode refuses a session ID without the `ses` prefix, so a UUID
    /// source ID (AntiGravity, Claude Code, Codex) is replaced by a fresh
    /// opencode-format ID and reported; an opencode ID is kept; a misfit
    /// `--session-id` is an error, as for UUID targets.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_target_needs_a_ses_id_and_replaces_a_uuid() {
        let (_temp, dir) = existing_dir();
        let opencode = TargetIdentityRules::for_agent(&AgentType::OpenCode);
        assert_eq!(opencode.session_id_format, SessionIdFormat::OpenCode);

        let resolved = resolve_identity(
            &source(Some(UUID_A), None, &[&dir]),
            &IdentityOverrides::default(),
            opencode,
            "opencode",
        )
        .unwrap();
        assert_eq!(resolved.session_id_source, SessionIdSource::Generated);
        assert!(
            opencode_identifier::is_session_id(&resolved.session_id),
            "{}",
            resolved.session_id
        );
        // opencode's own shape: ses_ + 12 hex + 14 base62.
        assert_eq!(resolved.session_id.len(), "ses_".len() + 26);
        assert_eq!(
            resolved.replaced_session_id,
            Some(ReplacedSessionId {
                session_id: UUID_A.into(),
                source: SessionIdSource::Metadata,
            })
        );
        let fidelity = FidelityReport::new(&resolved, 0, 0, 0, false, []);
        let report = format_identity_report(&resolved, &fidelity);
        assert!(
            report.contains("fresh opencode session ID")
                && report.contains(UUID_A)
                && report.contains("is not an opencode session ID"),
            "{report}"
        );

        // No source ID at all: still an opencode-format ID, not a UUID.
        let none = resolve_identity(
            &source(None, None, &[&dir]),
            &IdentityOverrides::default(),
            opencode,
            "opencode",
        )
        .unwrap();
        assert!(opencode_identifier::is_session_id(&none.session_id));
        assert_eq!(none.replaced_session_id, None);

        // An opencode source ID is kept, from metadata or from the flag.
        let kept = resolve_identity(
            &source(Some("ses_fe3a9c0b1d2eAbCdEfGhIjKlMn"), None, &[&dir]),
            &IdentityOverrides::default(),
            opencode,
            "opencode",
        )
        .unwrap();
        assert_eq!(
            (kept.session_id.as_str(), kept.session_id_source),
            ("ses_fe3a9c0b1d2eAbCdEfGhIjKlMn", SessionIdSource::Metadata)
        );
        let flag = resolve_identity(
            &source(Some(UUID_A), None, &[&dir]),
            &IdentityOverrides {
                session_id: Some("ses_chosen01".into()),
                ..Default::default()
            },
            opencode,
            "opencode",
        )
        .unwrap();
        assert_eq!(
            (flag.session_id.as_str(), flag.session_id_source),
            ("ses_chosen01", SessionIdSource::Flag)
        );

        // A --session-id opencode would refuse is an error naming the format.
        let err = resolve_identity(
            &source(None, None, &[&dir]),
            &IdentityOverrides {
                session_id: Some(UUID_B.into()),
                ..Default::default()
            },
            opencode,
            "opencode",
        )
        .unwrap_err();
        assert!(
            matches!(err, IdentityError::SessionIdFlagMisfit { .. }),
            "{err}"
        );
        let message = err.to_string();
        assert!(
            message.contains(UUID_B) && message.contains("opencode session IDs are `ses_"),
            "{message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn generic_stems_are_never_session_ids() {
        for stem in [
            "transcript",
            "transcript_full",
            "chat_history",
            "events",
            "Session",
        ] {
            assert!(is_generic_file_stem(stem), "{stem}");
        }
        let (_temp, dir) = existing_dir();
        let resolved = resolve_identity(
            &source(None, Some("transcript_full"), &[&dir]),
            &IdentityOverrides::default(),
            TargetIdentityRules::for_agent(&AgentType::Goose),
            "goose",
        )
        .unwrap();
        assert_eq!(resolved.session_id_source, SessionIdSource::Generated);
        assert_ne!(resolved.session_id, "transcript_full");
        for (agent, path) in [
            (AgentType::AntiGravity, "/x/logs-copy/transcript_full.jsonl"),
            (AgentType::ClaudeCode, "/x/session.jsonl"),
            (AgentType::Grok, "/x/chat_history.jsonl"),
            (AgentType::Codex, "/x/rollout.jsonl"),
        ] {
            assert_eq!(path_session_id(&agent, Path::new(path)), None, "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn path_rules_per_agent() {
        let cases = [
            (
                AgentType::AntiGravity,
                format!("/r/brain/{UUID_A}/.system_generated/logs/transcript_full.jsonl"),
                Some(UUID_A),
            ),
            (
                AgentType::AntiGravity,
                format!("/r/conversations/{UUID_A}.db"),
                Some(UUID_A),
            ),
            (
                AgentType::AntiGravity,
                format!("/flat/{UUID_A}.jsonl"),
                Some(UUID_A),
            ),
            (
                AgentType::Codex,
                format!("/c/2026/10/16/rollout-2026-10-16T09-00-00-{UUID_A}.jsonl"),
                Some(UUID_A),
            ),
            (
                AgentType::Codex,
                format!("/c/{UUID_A}.rollout.jsonl"),
                Some(UUID_A),
            ),
            (
                AgentType::Copilot,
                format!("/s/session-state/{UUID_A}/events.jsonl"),
                Some(UUID_A),
            ),
            (
                AgentType::ClaudeCode,
                format!("/p/-x/{UUID_A}.jsonl"),
                Some(UUID_A),
            ),
            (
                AgentType::Gemini,
                "/g/chats/session-2026-10-16T09-00-0f3c2a4e.jsonl".to_string(),
                None,
            ),
        ];
        for (agent, path, expected) in cases {
            assert_eq!(
                path_session_id(&agent, Path::new(&path)).as_deref(),
                expected,
                "{path}"
            );
        }
        assert_eq!(
            ahr_path_session_id(Path::new("/r/session-abc/events.ahr")).as_deref(),
            Some("session-abc")
        );
    }

    /// An OpenCode SQLite store's selected `session` row supplies the
    /// metadata ID and working directory; opencode's own `opencode.db` name is
    /// not compared with it, a `<ses_id>.db` that disagrees is warned about,
    /// and a store with several sessions says which one was taken.
    #[test]
    #[serial_test::parallel(env)]
    fn an_opencode_session_row_is_the_source_metadata() {
        let row = |session_count| OpenCodeSqliteSession {
            id: "ses_0123456789abcdefghijklmnop".to_string(),
            directory: Some("/work/project".to_string()),
            session_count,
        };
        let store = Path::new("/data/opencode/opencode.db");
        let native = SourceIdentity::from_session_events(&AgentType::OpenCode, store, &[])
            .with_opencode_session(store, &row(1));
        assert_eq!(
            native.metadata_session_id.as_deref(),
            Some("ses_0123456789abcdefghijklmnop")
        );
        assert_eq!(native.metadata_cwds, vec![PathBuf::from("/work/project")]);
        assert!(native.warnings.is_empty(), "{:?}", native.warnings);

        let named = Path::new("/out/ses_zzzzzzzzzzzzzzzzzzzzzzzzzz.db");
        let mismatched = SourceIdentity::from_session_events(&AgentType::OpenCode, named, &[])
            .with_opencode_session(named, &row(3));
        assert_eq!(
            mismatched.metadata_session_id.as_deref(),
            Some("ses_0123456789abcdefghijklmnop")
        );
        assert!(
            mismatched.warnings.iter().any(|w| w.contains("the path names")),
            "{:?}",
            mismatched.warnings
        );
        assert!(
            mismatched.warnings.iter().any(|w| w.contains("holds 3 sessions")),
            "{:?}",
            mismatched.warnings
        );

        let no_directory = SourceIdentity::default().with_opencode_session(
            store,
            &OpenCodeSqliteSession {
                directory: None,
                ..row(1)
            },
        );
        assert!(no_directory.metadata_cwds.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cwd_precedence_and_errors() {
        let (_temp, dir) = existing_dir();
        let other = dir.join("other");
        std::fs::create_dir(&other).unwrap();
        let src = source(Some(UUID_A), None, &[&dir]);

        let from_flag = resolve_identity(
            &src,
            &IdentityOverrides {
                cwd: Some(other.clone()),
                ..Default::default()
            },
            claude(),
            "claude-code",
        )
        .unwrap();
        assert_eq!(
            (from_flag.cwd.as_deref(), from_flag.cwd_source),
            (Some(other.as_path()), Some(CwdSource::Flag))
        );
        let from_metadata =
            resolve_identity(&src, &IdentityOverrides::default(), claude(), "claude-code").unwrap();
        assert_eq!(
            (from_metadata.cwd.as_deref(), from_metadata.cwd_source),
            (Some(dir.as_path()), Some(CwdSource::Metadata))
        );

        // None recorded: an error naming --cwd for a keyed target, an empty
        // cwd with a warning for a target that only records it.
        let bare = source(Some(UUID_A), None, &[]);
        let err = resolve_identity(
            &bare,
            &IdentityOverrides::default(),
            claude(),
            "claude-code",
        )
        .unwrap_err();
        assert!(err.to_string().contains("--cwd"), "{err}");
        let codex = resolve_identity(
            &bare,
            &IdentityOverrides::default(),
            TargetIdentityRules::for_agent(&AgentType::Codex),
            "codex",
        )
        .unwrap();
        assert_eq!(codex.cwd, None);
        assert!(codex.warnings.iter().any(|w| w.contains("--cwd")));

        // A relative recorded cwd would resolve against the process cwd, so
        // it is never used.
        let relative = source(Some(UUID_A), None, &[Path::new("some/rel")]);
        let err = resolve_identity(
            &relative,
            &IdentityOverrides::default(),
            claude(),
            "claude-code",
        )
        .unwrap_err();
        assert!(
            matches!(err, IdentityError::NoWorkingDirectory { .. })
                && err.to_string().contains("some/rel"),
            "{err}"
        );
        let codex = resolve_identity(
            &relative,
            &IdentityOverrides::default(),
            TargetIdentityRules::for_agent(&AgentType::Codex),
            "codex",
        )
        .unwrap();
        assert_eq!(codex.cwd, None);

        // Several: an error listing them, unless --cwd chooses.
        let two = source(Some(UUID_A), None, &[&dir, &other]);
        let err = resolve_identity(&two, &IdentityOverrides::default(), claude(), "claude-code")
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("--cwd")
                && message.contains(&dir.display().to_string())
                && message.contains(&other.display().to_string()),
            "{message}"
        );
        assert!(
            resolve_identity(
                &two,
                &IdentityOverrides {
                    cwd: Some(other.clone()),
                    ..Default::default()
                },
                claude(),
                "claude-code"
            )
            .is_ok()
        );

        // Missing: an error unless --allow-missing-cwd, for flag and metadata.
        let gone = dir.join("gone");
        for (src, overrides) in [
            (
                source(Some(UUID_A), None, &[&gone]),
                IdentityOverrides::default(),
            ),
            (
                source(Some(UUID_A), None, &[&dir]),
                IdentityOverrides {
                    cwd: Some(gone.clone()),
                    ..Default::default()
                },
            ),
        ] {
            let err = resolve_identity(&src, &overrides, claude(), "claude-code").unwrap_err();
            assert!(
                matches!(err, IdentityError::MissingWorkingDirectory { .. })
                    && err.to_string().contains(&gone.display().to_string())
                    && err.to_string().contains("--allow-missing-cwd"),
                "{err}"
            );
            let allowed = resolve_identity(
                &src,
                &IdentityOverrides {
                    allow_missing_cwd: true,
                    ..overrides
                },
                claude(),
                "claude-code",
            )
            .unwrap();
            assert_eq!(allowed.cwd.as_deref(), Some(gone.as_path()));
            assert!(!allowed.cwd_exists);
        }
    }

    /// An archived session is imported and resumed on any executor
    /// (`specs/Fleet-Session-Archive.md`), so a recorded working directory is
    /// absolute or relative by the form it was written in, not by the host
    /// that reads it: a Windows `C:\…` on Linux and a `/home/…` on Windows
    /// are absolute, missing directories rather than relative ones.
    #[test]
    #[serial_test::parallel(env)]
    fn recorded_cwds_are_absolute_by_the_form_they_were_written_in() {
        for cwd in [
            r"C:\w\p",
            "C:/w/p",
            r"\\server\share\p",
            r"\\?\C:\w\p",
            "/home/u/p",
        ] {
            let resolved = resolve_identity(
                &source(Some(UUID_A), None, &[Path::new(cwd)]),
                &IdentityOverrides {
                    allow_missing_cwd: true,
                    ..Default::default()
                },
                claude(),
                "claude-code",
            )
            .unwrap_or_else(|err| panic!("{cwd}: {err}"));
            assert_eq!(
                (resolved.cwd.as_deref(), resolved.cwd_source),
                (Some(Path::new(cwd)), Some(CwdSource::Metadata)),
                "{cwd}"
            );
        }
        // Relative in every form: resolving them would consult the process cwd
        // (or, for `C:rel` and `\rel`, the current directory of a drive).
        for cwd in ["some/rel", r"some\rel", "C:rel", r"\rel"] {
            let err = resolve_identity(
                &source(Some(UUID_A), None, &[Path::new(cwd)]),
                &IdentityOverrides {
                    allow_missing_cwd: true,
                    ..Default::default()
                },
                claude(),
                "claude-code",
            )
            .unwrap_err();
            assert!(
                matches!(err, IdentityError::NoWorkingDirectory { .. }),
                "{cwd}: {err}"
            );
        }
    }

    /// A recorded directory that is absolute only in another OS's form is
    /// missing on this host, even where the host would resolve it to an
    /// existing directory: `/Users/u/Temp/x` read on Windows names
    /// `<current drive>:\Users\u\Temp\x`, a directory the process's current
    /// drive picked, which is never used implicitly.
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_posix_cwd_read_on_windows_is_missing_even_if_the_current_drive_has_it() {
        use std::path::{Component, Prefix};

        let (_temp, dir) = existing_dir();
        let current = std::env::current_dir().unwrap();
        let drive = |path: &Path| match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) => Some(letter.to_ascii_uppercase()),
                _ => None,
            },
            _ => None,
        };
        // `/…` resolves against the current drive; the temporary directory
        // must be on it for the POSIX spelling to name an existing directory.
        let temp_drive = drive(&dir).expect("temp dir on a drive");
        assert_eq!(drive(&current), Some(temp_drive), "{}", current.display());
        let posix: String = dir
            .components()
            .skip(1)
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .filter(|part| part != "\\")
            .fold(String::new(), |path, part| format!("{path}/{part}"));
        assert!(Path::new(&posix).is_dir(), "{posix} resolves on this drive");

        let src = source(Some(UUID_A), None, &[Path::new(&posix)]);
        let err = resolve_identity(&src, &IdentityOverrides::default(), claude(), "claude-code")
            .unwrap_err();
        assert!(
            matches!(err, IdentityError::MissingWorkingDirectory { .. }),
            "{posix}: {err}"
        );
        let allowed = resolve_identity(
            &src,
            &IdentityOverrides {
                allow_missing_cwd: true,
                ..Default::default()
            },
            claude(),
            "claude-code",
        )
        .unwrap();
        assert_eq!(allowed.cwd.as_deref(), Some(Path::new(&posix)));
        assert!(!allowed.cwd_exists);
    }

    /// OpenCode writes a Windows working directory with forward slashes; the
    /// same directory recorded in another spelling is one workspace, not the
    /// "several workspaces" error.
    #[test]
    #[serial_test::parallel(env)]
    fn one_directory_recorded_in_two_spellings_is_one_workspace() {
        let session = OpenCodeSqliteSession {
            id: "ses_0123456789abcdefghijklmnop".to_string(),
            directory: Some("c:/w/p/".to_string()),
            session_count: 1,
        };
        for recorded in [r"C:\w\p", r"\\?\C:\w\p"] {
            let identity = source(None, None, &[Path::new(recorded)])
                .with_opencode_session(Path::new("opencode.db"), &session);
            assert_eq!(identity.metadata_cwds, vec![PathBuf::from(recorded)]);
        }
        // A different directory is still a second workspace.
        let other = OpenCodeSqliteSession {
            directory: Some("C:/w/q".to_string()),
            ..session
        };
        let identity = source(None, None, &[Path::new(r"C:\w\p")])
            .with_opencode_session(Path::new("opencode.db"), &other);
        assert_eq!(
            identity.metadata_cwds,
            vec![PathBuf::from(r"C:\w\p"), PathBuf::from("C:/w/q")]
        );
    }

    /// A synthetic `antigravity-cli` data root holding conversation `id`'s
    /// database, whose `trajectory_metadata_blob` row names no workspace (as
    /// eli-pc's two did), and a `history.jsonl` of `lines`.
    fn agy_root_without_workspace(
        id: &str,
        lines: &[serde_json::Value],
    ) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".gemini").join("antigravity-cli");
        let database = root.join("conversations").join(format!("{id}.db"));
        crate::agy_session::trajectory::fixture::write_database(&database, id, &[]);
        // A `CortexTrajectoryMetadata` with neither field 1 (`workspaces`) nor
        // field 7 (`workspace_uris`): only an invented varint field 2 = 1.
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                [vec![(2_u8 << 3), 1]],
            )
            .unwrap();
        let history: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(root.join("history.jsonl"), history).unwrap();
        (temp, database)
    }

    /// FSA2w G2: a conversation database that records no workspace leaves
    /// the identity without a working directory, although `agy`'s prompt
    /// history names one for the conversation. The history's agreeing
    /// entries now give it, in the Windows form they were written in, on
    /// every host; other conversations' entries do not count.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_workspace_falls_back_to_the_prompt_history() {
        let (_temp, database) = agy_root_without_workspace(
            UUID_A,
            &[
                serde_json::json!({"conversationId": UUID_B, "display": "x", "timestamp": 1,
                    "workspace": "D:\\other"}),
                serde_json::json!({"conversationId": UUID_A, "display": "x", "timestamp": 2,
                    "workspace": "C:\\w\\p"}),
                serde_json::json!({"conversationId": UUID_A, "display": "y", "timestamp": 3,
                    "workspace": "C:\\w\\p"}),
            ],
        );
        let identity = SourceIdentity {
            path_session_id: Some(UUID_A.to_string()),
            ..SourceIdentity::default()
        }
        .with_agy_database(&database);
        assert_eq!(identity.metadata_session_id.as_deref(), Some(UUID_A));
        assert!(identity.metadata_cwds.is_empty(), "the database names none");

        let identity = identity.with_agy_prompt_history(&database);
        assert_eq!(identity.metadata_cwds, vec![PathBuf::from(r"C:\w\p")]);
        assert!(identity.warnings.is_empty(), "{:?}", identity.warnings);
    }

    /// FSA2w G2: entries of the conversation that name different
    /// directories give no working directory, with a warning; a workspace the
    /// database recorded is never replaced by the history's.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_prompt_history_that_disagrees_gives_no_workspace() {
        let lines = [
            serde_json::json!({"conversationId": UUID_A, "display": "x", "timestamp": 1,
                "workspace": "C:\\w\\p"}),
            serde_json::json!({"conversationId": UUID_A, "display": "y", "timestamp": 2,
                "workspace": "C:\\w\\q"}),
        ];
        let (_temp, database) = agy_root_without_workspace(UUID_A, &lines);
        let identity = SourceIdentity::default()
            .with_agy_database(&database)
            .with_agy_prompt_history(&database);
        assert!(
            identity.metadata_cwds.is_empty(),
            "{:?}",
            identity.metadata_cwds
        );
        assert_eq!(identity.warnings.len(), 1, "{:?}", identity.warnings);
        assert!(
            identity.warnings[0].contains("2 workspaces"),
            "{:?}",
            identity.warnings
        );

        let recorded = source(Some(UUID_A), None, &[Path::new("/work/proj")])
            .with_agy_prompt_history(&database);
        assert_eq!(recorded.metadata_cwds, vec![PathBuf::from("/work/proj")]);
        assert!(recorded.warnings.is_empty(), "{:?}", recorded.warnings);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn stem_keyed_targets_refuse_a_mismatched_file_name() {
        let ok = Path::new("/o").join(format!("{UUID_A}.jsonl"));
        assert!(check_output_file_name(&ok, UUID_A, "jsonl", claude(), "claude-code").is_ok());
        let err = check_output_file_name(
            Path::new("/o/not-the-id.jsonl"),
            UUID_A,
            "jsonl",
            claude(),
            "claude-code",
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("not-the-id")
                && message.contains(UUID_A)
                && message.contains("--output"),
            "{message}"
        );
        // Codex finds rollouts by the UUID inside the name, not the stem.
        assert!(
            check_output_file_name(
                Path::new("/o/anything.rollout.jsonl"),
                UUID_A,
                "rollout.jsonl",
                TargetIdentityRules::for_agent(&AgentType::Codex),
                "codex"
            )
            .is_ok()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn line_keys_are_metadata_for_claude_code_sources() {
        let mut event = SessionFileEvent::new(
            "e1".into(),
            SessionEntryType::UserMessage {
                content: "hi".into(),
            },
            0,
            AgentType::ClaudeCode,
        );
        event.raw_json = Some(format!(r#"{{"sessionId":"{UUID_A}","cwd":"/w/p"}}"#));
        let identity = SourceIdentity::from_session_events(
            &AgentType::ClaudeCode,
            Path::new("/p/-w-p/session.jsonl"),
            &[event],
        );
        assert_eq!(identity.metadata_session_id.as_deref(), Some(UUID_A));
        assert_eq!(identity.metadata_cwds, vec![PathBuf::from("/w/p")]);
        assert_eq!(identity.path_session_id, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fidelity_report_lists_tool_names_and_leaves_live_state_unchecked() {
        let (_temp, dir) = existing_dir();
        let identity = resolve_identity(
            &source(Some(UUID_A), None, &[&dir]),
            &IdentityOverrides::default(),
            claude(),
            "claude-code",
        )
        .unwrap();
        let report = FidelityReport::new(
            &identity,
            10,
            7,
            2,
            true,
            ["view_file", "run_command", "view_file"],
        );
        assert_eq!(report.source_tool_names, vec!["run_command", "view_file"]);
        assert_eq!(report.live_state, None);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["session_id_source"], "metadata");
        assert_eq!(json["cwd_source"], "metadata");
        assert_eq!(json["tool_names"], "source");
        assert!(json["live_state"].is_null());
        let text = format_identity_report(&identity, &report);
        for needle in [
            UUID_A,
            "from metadata",
            "2 line(s) skipped",
            "Lossy input: yes",
            "view_file",
            "not checked",
        ] {
            assert!(text.contains(needle), "{needle} missing in:\n{text}");
        }
    }
}
