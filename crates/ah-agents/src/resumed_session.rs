// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Carrying a resumed fork's seeded session into the home the agent runs in.
//!
//! A resumed launch (a dormant session relaunched over its restored session, a
//! session branch's child; `specs/Agent-Time-Travel.md`) continues a native
//! session the session forker wrote into the fork's workspace, in the
//! workspace's spelling of the agent's home layout
//! (`ah_core::SessionForker::fork_session_with_messages`). The agent does not
//! run there: it runs in the home its launcher gives it — the AH-managed agent
//! home (`--home-isolation isolated`) or the caller's own (`host`) — where its
//! configuration and credentials are. Pointing the agent's `HOME` at the
//! workspace instead would cost it its authentication.
//!
//! So the launcher is told where the seeded session is
//! (`ah <agent> --resume-session-file <path>`,
//! [`crate::traits::AgentLaunchConfig::resumed_session_file`]), and each
//! adapter carries it, before the agent starts, to where that agent looks for
//! the session it is asked to resume, in the home and working directory of
//! this launch:
//!
//! | Agent | Carried to |
//! |---|---|
//! | Claude Code | `<claude config dir>/projects/<slug of the cwd>/<id>.jsonl` ([`carry_claude_session`]) |
//! | Codex | `$CODEX_HOME/sessions/…/rollout-…-<thread>.jsonl` ([`carry_codex_rollout`]) |
//! | Gemini CLI | `~/.gemini/tmp/<project slug>/chats/session-….jsonl`, registered for the cwd ([`carry_gemini_session`]) |
//! | Qwen Code | `~/.qwen/projects/<sanitized cwd>/chats/<id>.jsonl` ([`carry_qwen_session`]) |
//! | Grok Build | `$GROK_HOME/sessions/<encoded cwd>/<id>/` ([`carry_grok_session`]) |
//! | goose | the session's rows imported into `sessions.db` ([`carry_goose_session`]) |
//! | opencode | the session imported by `opencode import` ([`opencode_import_document`]) |
//!
//! A relaunch of a session whose process was lost also names the directory the
//! lost execution ran in (`ah <agent> --resume-recover-cwd`): that execution's
//! own transcript, positively attributed to it, can hold turns the recorded
//! history the seed was written from never received, and
//! [`recover_lost_claude_session`] resumes it instead when it is the more
//! complete of the two.
//!
//! A fork is a new session with a fresh native ID, so carrying it never
//! replaces another session: a destination that already holds different
//! content is refused, except a transcript that continues the seeded one
//! (the agent resumed it on an earlier launch of the same record), which is
//! kept.

use std::path::{Path, PathBuf};

use crate::traits::{AgentError, AgentLaunchConfig, AgentResult};

/// The seeded session file a resumed launch names, checked: an absolute path,
/// without `..` components, to an existing regular file. It is returned with
/// its symlinks resolved, so the destination an adapter derives from it (a
/// Codex rollout's path below `sessions/`, a Grok session's directory) is
/// built from the file's own name and directories.
///
/// The launcher has already checked that the file is inside the workspace it
/// launches in ([`check_seeded_session_file`]).
pub fn seeded_session_file(config: &AgentLaunchConfig) -> AgentResult<Option<PathBuf>> {
    let Some(path) = config.resumed_session_file.as_deref() else {
        return Ok(None);
    };
    if !path.is_absolute() {
        return Err(carry_error(format!(
            "the resumed session file {} is not an absolute path",
            path.display()
        )));
    }
    if has_parent_dir(path) {
        return Err(carry_error(format!(
            "the resumed session file {} has `..` components",
            path.display()
        )));
    }
    if !path.is_file() {
        return Err(carry_error(format!(
            "the resumed session file {} does not exist",
            path.display()
        )));
    }
    let resolved = dunce::canonicalize(path).map_err(|error| io_error("resolving", path, error))?;
    Ok(Some(resolved))
}

/// Check the seeded session file a resumed launch names
/// (`ah <agent> --resume-session-file`) against `workspace`, the directory the
/// launch runs in: it must be strictly inside it, lexically (absolute, no
/// `..`) and with every symlink resolved, as the REST server checks a branch
/// child's record (`ah_rest_server::branch_resume`). The forker writes the
/// session in the fork's workspace, so a file anywhere else is not a seeded
/// session, and is never copied into an agent home or imported into its store.
/// Returns the resolved path.
pub fn check_seeded_session_file(path: &Path, workspace: &Path) -> AgentResult<PathBuf> {
    let refused = |why: &str| {
        carry_error(format!(
            "the resumed session file {} {why} the launch's working directory {}",
            path.display(),
            workspace.display()
        ))
    };
    if !path.is_absolute() || has_parent_dir(path) {
        return Err(refused("is not an absolute path without `..` inside"));
    }
    let workspace_resolved =
        dunce::canonicalize(workspace).map_err(|error| io_error("resolving", workspace, error))?;
    let resolved = dunce::canonicalize(path).map_err(|error| io_error("resolving", path, error))?;
    if resolved == workspace_resolved || !resolved.starts_with(&workspace_resolved) {
        return Err(refused("is not inside"));
    }
    if !resolved.is_file() {
        return Err(carry_error(format!(
            "the resumed session file {} is not a regular file",
            path.display()
        )));
    }
    Ok(resolved)
}

fn has_parent_dir(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
}

/// The value the agent's process sees for `name`: this launch's own
/// `env_vars` (applied to the child last) before the process environment.
pub fn child_env(config: &AgentLaunchConfig, name: &str) -> Option<PathBuf> {
    config
        .env_vars
        .iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(name).ok())
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
}

/// The Claude Code config directory the agent's process uses, where a
/// resumed session is carried ([`carry_claude_session`]): this launch's own
/// `CLAUDE_CONFIG_DIR` when it sets one; otherwise, for an isolated home,
/// `<home>/.claude` (the launcher keeps an inherited `CLAUDE_CONFIG_DIR` from
/// the agent, so the managed home's configuration and credentials are the
/// ones it reads, and a sandbox drops it from the agent's environment anyway);
/// otherwise the inherited `CLAUDE_CONFIG_DIR`, else `~/.claude`.
///
/// Before, an inherited `CLAUDE_CONFIG_DIR` was always taken: an `ah server`
/// started with one carried a relaunched session there while its isolated,
/// sandboxed agent looked in `<home>/.claude`, and `claude --resume` answered
/// "No conversation found".
pub fn claude_config_dir(config: &AgentLaunchConfig, isolated_home: bool) -> PathBuf {
    let from_launch = config
        .env_vars
        .iter()
        .rev()
        .find(|(key, _)| key == "CLAUDE_CONFIG_DIR")
        .map(|(_, value)| PathBuf::from(value))
        .filter(|value| !value.as_os_str().is_empty());
    if let Some(dir) = from_launch {
        return dir;
    }
    if isolated_home {
        return child_home(config, true).join(".claude");
    }
    child_env(config, "CLAUDE_CONFIG_DIR")
        .unwrap_or_else(|| child_home(config, false).join(".claude"))
}

/// The `HOME` the agent's process runs with: `config.home_dir` when the
/// adapter sets `HOME` to it (`sets_home`), else the inherited one, either
/// way unless this launch's own `env_vars` name another.
pub fn child_home(config: &AgentLaunchConfig, sets_home: bool) -> PathBuf {
    let from_launch_env = config
        .env_vars
        .iter()
        .rev()
        .find(|(key, _)| key == "HOME")
        .map(|(_, value)| PathBuf::from(value));
    if let Some(home) = from_launch_env {
        return home;
    }
    if sets_home {
        return config.home_dir.clone();
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| config.home_dir.clone())
}

fn carry_error(message: String) -> AgentError {
    AgentError::SessionImportFailed(format!("cannot resume the seeded session: {message}"))
}

fn io_error(what: &str, path: &Path, error: std::io::Error) -> AgentError {
    carry_error(format!("{what} {}: {error}", path.display()))
}

/// The working directory spelled as the agent derives its project from it:
/// with symlinks resolved, as the kernel reports a process's cwd.
fn physical_cwd(cwd: &Path) -> PathBuf {
    dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
}

fn file_stem(source: &Path) -> AgentResult<String> {
    source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .map(str::to_string)
        .ok_or_else(|| carry_error(format!("{} names no session", source.display())))
}

/// Install `bytes` at `destination` without replacing another session.
///
/// An absent destination is created atomically (a temporary file persisted
/// without clobbering), a destination with the same content, or one that
/// continues it, is left as it is, and any other content is refused.
fn install_session_file(destination: &Path, bytes: &[u8]) -> AgentResult<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| carry_error(format!("{} has no parent directory", destination.display())))?;
    std::fs::create_dir_all(parent).map_err(|error| io_error("creating", parent, error))?;
    loop {
        match std::fs::read(destination) {
            Ok(existing) if existing.starts_with(bytes) => return Ok(()),
            Ok(_) => {
                return Err(carry_error(format!(
                    "{} already holds a different session",
                    destination.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("reading", destination, error)),
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|error| io_error("creating a file in", parent, error))?;
        std::io::Write::write_all(&mut temp, bytes)
            .map_err(|error| io_error("writing", temp.path(), error))?;
        match temp.persist_noclobber(destination) {
            Ok(_) => return Ok(()),
            // Created concurrently: compare with what is there now.
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error("installing", destination, error.error)),
        }
    }
}

/// `jsonl` with every record's top-level `cwd` set to `cwd`. A line that is
/// not a JSON object is kept verbatim.
fn with_recorded_cwd(jsonl: &[u8], cwd: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(jsonl.len());
    for line in jsonl.split_inclusive(|byte| *byte == b'\n') {
        let (body, newline) = match line.strip_suffix(b"\n") {
            Some(body) => (body, &b"\n"[..]),
            None => (line, &b""[..]),
        };
        match serde_json::from_slice::<serde_json::Value>(body) {
            Ok(serde_json::Value::Object(mut record))
                if record.get("cwd").is_some_and(serde_json::Value::is_string) =>
            {
                record.insert(
                    "cwd".to_string(),
                    serde_json::Value::String(cwd.to_string()),
                );
                out.extend(
                    serde_json::to_vec(&serde_json::Value::Object(record))
                        .expect("a JSON object serializes"),
                );
                out.extend_from_slice(newline);
            }
            _ => out.extend_from_slice(line),
        }
    }
    out
}

/// Carry a Claude Code session into `claude_dir` (the agent's
/// `CLAUDE_CONFIG_DIR`, by default `<HOME>/.claude`) for a launch in `cwd`.
///
/// `claude --resume <id>` looks the session up as
/// `<claude_dir>/projects/<slug of its cwd>/<id>.jsonl`, and the records'
/// `cwd` must be the directory Claude Code runs in, so the session is written
/// under the slug of the physical `cwd` with that `cwd` recorded. The ID is
/// the source file's stem (the forker names the file after it).
pub fn carry_claude_session(source: &Path, claude_dir: &Path, cwd: &Path) -> AgentResult<PathBuf> {
    let session_id = file_stem(source)?;
    let project = physical_cwd(cwd);
    let destination = claude_dir
        .join("projects")
        .join(ah_core::agent_paths::claude_project_dir_name(&project))
        .join(format!("{session_id}.jsonl"));
    let bytes = std::fs::read(source).map_err(|error| io_error("reading", source, error))?;
    install_session_file(
        &destination,
        &with_recorded_cwd(&bytes, &project.to_string_lossy()),
    )?;
    Ok(destination)
}

/// One conversational element of a Claude Code transcript, as
/// [`recover_lost_claude_session`] compares two transcripts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ClaudeTurn {
    /// A user message's text.
    UserText(String),
    /// An assistant message's text. Not compared for containment: the
    /// recorded history keeps a bounded copy of it.
    AgentText,
    /// A tool call, by the id the agent gave it.
    ToolUse(String),
    /// A tool result, by the id of the call it answers.
    ToolResult(String),
}

/// The conversation `jsonl` holds: its main-thread user and assistant
/// messages, element by element, in order. Records of another kind
/// (attachments, request snapshots, summaries) and sub-agent records
/// (`isSidechain`) are not part of it. Lines that do not parse are skipped:
/// the agent may have been stopped in the middle of writing one.
fn claude_conversation(jsonl: &[u8]) -> Vec<ClaudeTurn> {
    let mut turns = Vec::new();
    for line in jsonl.split(|byte| *byte == b'\n') {
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        let role = record.get("type").and_then(serde_json::Value::as_str);
        if !matches!(role, Some("user" | "assistant"))
            || record.get("isSidechain").and_then(serde_json::Value::as_bool) == Some(true)
        {
            continue;
        }
        let user = role == Some("user");
        match record.pointer("/message/content") {
            Some(serde_json::Value::String(text)) if user => {
                turns.push(ClaudeTurn::UserText(text.clone()));
            }
            Some(serde_json::Value::String(_)) => turns.push(ClaudeTurn::AgentText),
            Some(serde_json::Value::Array(blocks)) => {
                for block in blocks {
                    let text = |key: &str| {
                        block.get(key).and_then(serde_json::Value::as_str).map(str::to_string)
                    };
                    match block.get("type").and_then(serde_json::Value::as_str) {
                        Some("text") if user => {
                            if let Some(text) = text("text") {
                                turns.push(ClaudeTurn::UserText(text));
                            }
                        }
                        Some("text") => turns.push(ClaudeTurn::AgentText),
                        Some("tool_use") => {
                            if let Some(id) = text("id") {
                                turns.push(ClaudeTurn::ToolUse(id));
                            }
                        }
                        Some("tool_result") => {
                            if let Some(id) = text("tool_use_id") {
                                turns.push(ClaudeTurn::ToolResult(id));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    turns
}

/// Whether `transcript` holds every user message, tool call and tool result
/// `seed` holds, each as many times. Assistant text is not compared (see
/// [`ClaudeTurn::AgentText`]).
///
/// A user message of the seed is held by an equal one in the transcript, or
/// by one that ends with it: a launch composes its first turn by putting text
/// in front of the prompt it was given (a prompt snapshot's task fragments,
/// `ah_prompt_assembly`, a sandbox notice), never after it, and the transcript
/// records the composed turn the agent received, while the recorded history
/// can hold the prompt alone.
/// Each transcript message holds one seed message at most.
fn holds_every_recorded_turn(transcript: &[ClaudeTurn], seed: &[ClaudeTurn]) -> bool {
    let mut used = vec![false; transcript.len()];
    seed.iter().filter(|turn| **turn != ClaudeTurn::AgentText).all(|turn| {
        let held = |candidate: &ClaudeTurn| match (turn, candidate) {
            (ClaudeTurn::UserText(wanted), ClaudeTurn::UserText(have)) => {
                have == wanted
                    || (!wanted.trim().is_empty() && have.trim_end().ends_with(wanted.trim()))
            }
            _ => candidate == turn,
        };
        // An exact match first, so a composed turn is not spent on a seed
        // message another transcript message equals.
        let found = transcript
            .iter()
            .enumerate()
            .position(|(index, candidate)| !used[index] && candidate == turn)
            .or_else(|| {
                transcript
                    .iter()
                    .enumerate()
                    .position(|(index, candidate)| !used[index] && held(candidate))
            });
        match found {
            Some(index) => {
                used[index] = true;
                true
            }
            None => false,
        }
    })
}

/// The largest transcript [`recover_lost_claude_session`] reads whole. A
/// larger one (or a seed larger than this) is not recovered from, and the
/// relaunch resumes its seed as before.
pub const MAX_RECOVERED_TRANSCRIPT_BYTES: u64 = 256 * 1024 * 1024;

/// Read `path` whole, or `None` when it is larger than
/// [`MAX_RECOVERED_TRANSCRIPT_BYTES`] or is not a regular file.
fn read_bounded(path: &Path) -> AgentResult<Option<Vec<u8>>> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("reading", path, error)),
    };
    if !metadata.is_file() || metadata.len() > MAX_RECOVERED_TRANSCRIPT_BYTES {
        return Ok(None);
    }
    std::fs::read(path).map(Some).map_err(|error| io_error("reading", path, error))
}

/// `jsonl` with every record's top-level `sessionId` set to `session_id`. A
/// line that is not a JSON object is kept verbatim.
fn with_session_id(jsonl: &[u8], session_id: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(jsonl.len());
    for line in jsonl.split_inclusive(|byte| *byte == b'\n') {
        let (body, newline) = match line.strip_suffix(b"\n") {
            Some(body) => (body, &b"\n"[..]),
            None => (line, &b""[..]),
        };
        match serde_json::from_slice::<serde_json::Value>(body) {
            Ok(serde_json::Value::Object(mut record))
                if record.get("sessionId").is_some_and(serde_json::Value::is_string) =>
            {
                record.insert(
                    "sessionId".to_string(),
                    serde_json::Value::String(session_id.to_string()),
                );
                out.extend(
                    serde_json::to_vec(&serde_json::Value::Object(record))
                        .expect("a JSON object serializes"),
                );
                out.extend_from_slice(newline);
            }
            _ => out.extend_from_slice(line),
        }
    }
    out
}

/// What [`LaunchTranscriptWatch::find`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTranscriptFinding {
    /// No transcript of the launch yet.
    Pending,
    /// The one transcript of the launch: its path and session id.
    Found(PathBuf, String),
    /// More than one candidate: none is attributed.
    Ambiguous,
}

/// The most of a transcript's head [`LaunchTranscriptWatch`] reads looking
/// for its first user message.
const LAUNCH_TRANSCRIPT_HEAD_BYTES: u64 = 1024 * 1024;

/// How long [`LaunchTranscriptWatch::spawn`] watches, after attributing the
/// first match, for a second one that makes it ambiguous and revokes it.
pub const LAUNCH_TRANSCRIPT_SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

/// The first main-thread user record of a Claude Code transcript: its `cwd`,
/// and the text of its message (a string content, or the last text block of
/// a block content: Claude Code puts its own context blocks before the
/// prompt).
#[derive(Debug, Clone, PartialEq, Eq)]
struct FirstUserRecord {
    cwd: Option<String>,
    text: String,
}

/// Read `path` up to its first main-thread user record, at most
/// [`LAUNCH_TRANSCRIPT_HEAD_BYTES`]. `None` when the head holds none (yet).
fn first_user_record(path: &Path) -> Option<FirstUserRecord> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    let mut reader =
        std::io::BufReader::new(std::io::Read::take(file, LAUNCH_TRANSCRIPT_HEAD_BYTES));
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        if record.get("type").and_then(serde_json::Value::as_str) != Some("user")
            || record.get("isSidechain").and_then(serde_json::Value::as_bool) == Some(true)
        {
            continue;
        }
        let text = match record.pointer("/message/content") {
            Some(serde_json::Value::String(text)) => text.clone(),
            Some(serde_json::Value::Array(blocks)) => blocks
                .iter()
                .rev()
                .find(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("text"))
                .and_then(|block| block.get("text").and_then(serde_json::Value::as_str))?
                .to_string(),
            _ => return None,
        };
        let cwd = record.get("cwd").and_then(serde_json::Value::as_str).map(str::to_string);
        return Some(FirstUserRecord { cwd, text });
    }
}

/// The size and modification time of a file, to tell a changed candidate
/// from one already judged.
type FileStamp = (u64, Option<std::time::SystemTime>);

/// Finds the transcript a Claude Code launch writes when the launch does not
/// name its conversation (no `--session-id`), to attribute it to the
/// execution without changing what Claude Code is given.
///
/// Claude Code names a new conversation itself, so the launcher learns its
/// transcript only once it appears: `<claude dir>/projects/<slug of cwd>/<id>.jsonl`.
/// That directory is shared (other sessions in the same working directory,
/// and the user's own in a host home), and a relaunch's prompt can be as
/// short as "continue", so a transcript is taken only on positive evidence
/// that this launch wrote it:
///
/// - it is new: absent from the directory when the watch was made, before
///   the agent started, and modified since;
/// - its first user message is this launch's: its `cwd` is the launch's
///   working directory, and its text ends with the launch's prompt. The
///   launcher may put text before the prompt it was given (a sandbox notice),
///   never after it, so an equal or a prefix-extended message is the
///   launch's, and a message that goes on past the prompt is not;
/// - no execution-transcript record attributes it already (to another
///   session, or another execution);
/// - it is the only such transcript: [`Self::find`] reports two as
///   [`LaunchTranscriptFinding::Ambiguous`]. [`Self::spawn`] attributes the
///   first unique match at once and revokes it if a second one appears
///   within [`LAUNCH_TRANSCRIPT_SETTLE`]. A launch without a prompt
///   attributes nothing.
///
/// Each candidate's head is read once per version of it (its size and
/// modification time): a rejected transcript is not read again until it
/// changes, and only up to its first user message.
#[derive(Debug, Clone)]
pub struct LaunchTranscriptWatch {
    project_dir: PathBuf,
    cwd: PathBuf,
    before: std::collections::HashSet<PathBuf>,
    started: std::time::SystemTime,
    prompt: String,
    attributions: Option<PathBuf>,
    /// The candidates judged so far, by path: the stamp they were judged at
    /// and whether they matched.
    judged: std::collections::HashMap<PathBuf, (FileStamp, bool)>,
    /// How many candidate heads were read, for tests.
    heads_read: usize,
}

impl LaunchTranscriptWatch {
    /// A watch for a launch in `cwd` with Claude Code's configuration
    /// directory `claude_dir` and the prompt `prompt`, made before the agent
    /// starts. `None` for a launch without a prompt.
    pub fn before_launch(claude_dir: &Path, cwd: &Path, prompt: Option<&str>) -> Option<Self> {
        let prompt = prompt.map(str::trim).filter(|prompt| !prompt.is_empty())?.to_string();
        let cwd = physical_cwd(cwd);
        let project_dir = claude_dir
            .join("projects")
            .join(ah_core::agent_paths::claude_project_dir_name(&cwd));
        let before = Self::transcripts(&project_dir).into_iter().collect();
        Some(Self {
            project_dir,
            cwd,
            before,
            // Coarse filesystem timestamps can round a write down: allow a
            // second before the watch.
            started: std::time::SystemTime::now() - std::time::Duration::from_secs(1),
            prompt,
            attributions: None,
            judged: std::collections::HashMap::new(),
            heads_read: 0,
        })
    }

    /// Refuse every transcript the execution-transcript record at `path`
    /// already attributes (`crate::recorded_native_sessions::EXECUTION_LEDGER_FILE_NAME`).
    #[must_use]
    pub fn refusing_attributed_in(mut self, path: PathBuf) -> Self {
        self.attributions = Some(path);
        self
    }

    /// How many candidate heads this watch has read.
    pub fn heads_read(&self) -> usize {
        self.heads_read
    }

    fn transcripts(project_dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(project_dir) else {
            return Vec::new();
        };
        entries
            .map_while(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .collect()
    }

    /// Whether `record` is the launch's first user message.
    fn is_launch_message(&self, record: &FirstUserRecord) -> bool {
        let same_cwd = record.cwd.as_deref().is_some_and(|cwd| {
            Path::new(cwd) == self.cwd || physical_cwd(Path::new(cwd)) == self.cwd
        });
        same_cwd && record.text.trim_end().ends_with(&self.prompt)
    }

    /// The transcripts that match now, with their session ids.
    fn matches(&mut self) -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        for path in Self::transcripts(&self.project_dir) {
            if self.before.contains(&path) {
                continue;
            }
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            let modified = metadata.modified().ok();
            if !metadata.is_file() || modified.is_none_or(|modified| modified < self.started) {
                continue;
            }
            let stamp = (metadata.len(), modified);
            let matched = match self.judged.get(&path) {
                Some((judged_at, matched)) if *judged_at == stamp => *matched,
                _ => {
                    self.heads_read += 1;
                    let matched = first_user_record(&path)
                        .is_some_and(|record| self.is_launch_message(&record));
                    self.judged.insert(path.clone(), (stamp, matched));
                    matched
                }
            };
            if !matched {
                continue;
            }
            if let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_string) {
                found.push((path, id));
            }
        }
        if !found.is_empty() {
            if let Some(record) = &self.attributions {
                let listed = crate::recorded_native_sessions::RecordedNativeSessions::load(record)
                    .unwrap_or_default();
                found.retain(|(path, _)| !listed.lists_path(path));
            }
        }
        found
    }

    /// Look for the launch's transcript now.
    pub fn find(&mut self) -> LaunchTranscriptFinding {
        let mut found = self.matches();
        match found.len() {
            0 => LaunchTranscriptFinding::Pending,
            1 => {
                let (path, id) = found.remove(0);
                LaunchTranscriptFinding::Found(path, id)
            }
            _ => LaunchTranscriptFinding::Ambiguous,
        }
    }

    /// Look for the launch's transcript every `poll`, on a thread of its own,
    /// and hand the first unique match to `record` at once (its session id
    /// and path): the launcher can be killed a moment after its agent starts,
    /// and an attribution that waited would be lost with it. The thread then
    /// watches for `settle`: a second match in that time means the first was
    /// not proven, and it is handed to `revoke`. A second match before any
    /// first, or two at once, records nothing. Without a match by `deadline`
    /// the thread ends with nothing recorded.
    pub fn spawn(
        mut self,
        poll: std::time::Duration,
        settle: std::time::Duration,
        deadline: std::time::Duration,
        record: impl FnOnce(&str, &Path) + Send + 'static,
        revoke: impl FnOnce(&str, &Path) + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<LaunchTranscriptFinding>> {
        std::thread::Builder::new()
            .name("launch-transcript-attribution".to_string())
            .spawn(move || {
                let until = std::time::Instant::now() + deadline;
                let mut record = Some(record);
                // The attributed match, and when it was attributed.
                let mut first: Option<(PathBuf, String, std::time::Instant)> = None;
                loop {
                    let now = std::time::Instant::now();
                    let finding = self.find();
                    match (&first, finding) {
                        (None, LaunchTranscriptFinding::Ambiguous) => {
                            return LaunchTranscriptFinding::Ambiguous;
                        }
                        (None, LaunchTranscriptFinding::Found(path, id)) => {
                            if let Some(record) = record.take() {
                                record(&id, &path);
                            }
                            first = Some((path, id, now));
                        }
                        (None, LaunchTranscriptFinding::Pending) => {
                            if now >= until {
                                return LaunchTranscriptFinding::Pending;
                            }
                        }
                        (Some((path, id, _)), LaunchTranscriptFinding::Ambiguous) => {
                            revoke(id, path);
                            return LaunchTranscriptFinding::Ambiguous;
                        }
                        (Some((path, id, _)), LaunchTranscriptFinding::Found(other, _))
                            if other != *path =>
                        {
                            revoke(id, path);
                            return LaunchTranscriptFinding::Ambiguous;
                        }
                        // Still the one match (or no longer found, as a
                        // transcript an attribution now lists is not):
                        // the attribution stands once the window has passed.
                        (Some((path, id, since)), _) => {
                            if now.duration_since(*since) >= settle {
                                return LaunchTranscriptFinding::Found(path.clone(), id.clone());
                            }
                        }
                    }
                    std::thread::sleep(poll);
                }
            })
    }
}

/// A Claude Code session a relaunch recovered from the transcript its lost
/// execution left ([`recover_lost_claude_session`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredClaudeSession {
    /// The fresh session ID it is installed under, which the launch resumes.
    pub session_id: String,
    /// Where it is installed: `<claude_dir>/projects/<slug of cwd>/<id>.jsonl`.
    pub path: PathBuf,
    /// The transcript it was recovered from.
    pub source: PathBuf,
}

/// Recover the conversation a relaunched Claude Code session had from the
/// transcript its lost execution left, when that transcript is more complete
/// than the session the relaunch was seeded with.
///
/// A relaunch is seeded from the session's recorded history
/// ([`carry_claude_session`] carries that seed). The history is a projection
/// of the agent's transcript that the recorder writes as the agent works, so
/// an execution lost mid-turn (its process killed with the server under it)
/// can leave a transcript that holds turns the history never received: in
/// the worst case the history holds no turn at all, and the relaunch would
/// start a new conversation.
///
/// Only a transcript positively attributed to the lost execution is a
/// candidate: `attributed` lists the transcripts the session's executions
/// ran, the most recent first, from the execution-transcript record
/// (`crate::recorded_native_sessions::execution_transcripts_of`). The agent's
/// home is shared: the AH-managed one by every session of the agent, and with
/// `--home-isolation host` the user's own. So the directory under `lost_cwd`'s
/// project key can hold other sessions' transcripts, and the user's own, and
/// none of them is ever taken. The candidate is the most recent attributed
/// transcript that is in that directory (the lost execution ran in
/// `lost_cwd`), holds a conversation and is no larger than
/// [`MAX_RECOVERED_TRANSCRIPT_BYTES`]. With no such transcript nothing is
/// recovered, even when the seed is empty.
///
/// The candidate is compared with `seed` (the seeded session file, if the
/// relaunch has one) by their conversations ([`claude_conversation`]). It is
/// recovered only when it holds every user message, tool call and tool result
/// the seed holds ([`holds_every_recorded_turn`]) and more elements than the
/// seed, so a recorded turn is never dropped: a seed holding something the
/// transcript lacks (a turn delivered while the session was dormant, which no
/// execution wrote) is kept as it is. The recovered transcript is installed,
/// verbatim but for its records' `cwd` and `sessionId`, as a new session under
/// `cwd`'s project key with a fresh ID; the transcript it came from is not
/// changed.
///
/// Returns `None` when there is nothing to recover.
pub fn recover_lost_claude_session(
    claude_dir: &Path,
    lost_cwd: &Path,
    attributed: &[PathBuf],
    seed: Option<&Path>,
    cwd: &Path,
) -> AgentResult<Option<RecoveredClaudeSession>> {
    let lost_project = physical_cwd(&claude_dir.join("projects").join(
        ah_core::agent_paths::claude_project_dir_name(&physical_cwd(lost_cwd)),
    ));
    let mut candidate = None;
    for path in attributed {
        let resolved = physical_cwd(path);
        let in_lost_project = resolved.parent() == Some(lost_project.as_path())
            && resolved.extension().is_some_and(|ext| ext == "jsonl");
        if !in_lost_project {
            continue;
        }
        let Some(bytes) = read_bounded(&resolved)? else {
            continue;
        };
        let turns = claude_conversation(&bytes);
        if !turns.is_empty() {
            candidate = Some((resolved, bytes, turns));
            break;
        }
    }
    let Some((source, bytes, turns)) = candidate else {
        return Ok(None);
    };
    if let Some(seed) = seed {
        let Some(seed_bytes) = read_bounded(seed)? else {
            return Ok(None);
        };
        let seeded = claude_conversation(&seed_bytes);
        if turns.len() <= seeded.len() || !holds_every_recorded_turn(&turns, &seeded) {
            return Ok(None);
        }
    }
    let session_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let project = physical_cwd(cwd);
    let path = claude_dir
        .join("projects")
        .join(ah_core::agent_paths::claude_project_dir_name(&project))
        .join(format!("{session_id}.jsonl"));
    let rewritten = with_session_id(
        &with_recorded_cwd(&bytes, &project.to_string_lossy()),
        &session_id,
    );
    install_session_file(&path, &rewritten)?;
    Ok(Some(RecoveredClaudeSession {
        session_id,
        path,
        source,
    }))
}

/// Carry a Qwen Code session into the Qwen home under `home` for a launch in
/// `cwd`: `<home>/.qwen/projects/<sanitized cwd>/chats/<id>.jsonl`, the
/// directory `qwen -r <id>` scans, with that `cwd` recorded.
///
/// Qwen Code may take its project root from `$PWD` (the launch's spelling of
/// `cwd`) or from the kernel's (symlinks resolved); when the two differ the
/// session is carried under both, and the first is returned.
pub fn carry_qwen_session(source: &Path, home: &Path, cwd: &Path) -> AgentResult<PathBuf> {
    let session_id = file_stem(source)?;
    let bytes = std::fs::read(source).map_err(|error| io_error("reading", source, error))?;
    let physical = physical_cwd(cwd);
    let mut spellings = vec![cwd.to_path_buf()];
    if physical != cwd {
        spellings.push(physical);
    }
    let mut carried = Vec::new();
    for project in spellings {
        let destination = home
            .join(".qwen")
            .join("projects")
            .join(ah_core::agent_paths::qwen_project_dir_name(&project))
            .join("chats")
            .join(format!("{session_id}.jsonl"));
        install_session_file(
            &destination,
            &with_recorded_cwd(&bytes, &project.to_string_lossy()),
        )?;
        carried.push(destination);
    }
    Ok(carried.swap_remove(0))
}

/// Carry a Codex rollout into `codex_home` (the `CODEX_HOME` Codex runs
/// with), at its path below `sessions/`, where `codex resume <thread>` finds
/// it by the thread UUID in its name.
pub fn carry_codex_rollout(source: &Path, codex_home: &Path) -> AgentResult<PathBuf> {
    let components: Vec<_> = source.components().collect();
    let below_sessions = components
        .iter()
        .rposition(|component| component.as_os_str() == "sessions")
        .map(|index| components[index + 1..].iter().collect::<PathBuf>())
        .filter(|relative| relative.components().count() > 0)
        .unwrap_or_else(|| PathBuf::from(source.file_name().unwrap_or_default()));
    if below_sessions.as_os_str().is_empty()
        || !below_sessions
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
    {
        return Err(carry_error(format!(
            "{} is not a rollout below a `sessions` directory",
            source.display()
        )));
    }
    let destination = codex_home.join("sessions").join(below_sessions);
    // The same file reached through two spellings of one directory.
    if let (Ok(a), Ok(b)) = (
        std::fs::canonicalize(source),
        std::fs::canonicalize(&destination),
    ) {
        if a == b {
            return Ok(destination);
        }
    }
    let bytes = std::fs::read(source).map_err(|error| io_error("reading", source, error))?;
    install_session_file(&destination, &bytes)?;
    Ok(destination)
}

/// Carry a Gemini CLI session into the Gemini home under `home` for a launch
/// in `cwd`.
///
/// `gemini --resume <id>` resolves the project through
/// `<home>/.gemini/projects.json` and scans that project's
/// `tmp/<slug>/chats/session-*.jsonl`, so `cwd` is registered there (reusing
/// its slug, or claiming a free one, and leaving other projects alone;
/// [`ah_core::prepare_gemini_session_path`]) and the transcript is copied into
/// its chats directory under its own name.
pub fn carry_gemini_session(source: &Path, home: &Path, cwd: &Path) -> AgentResult<PathBuf> {
    let file_name = source
        .file_name()
        .ok_or_else(|| carry_error(format!("{} names no session", source.display())))?;
    let project = physical_cwd(cwd);
    let chats_dir = ah_core::prepare_gemini_session_path(
        home,
        &project,
        &file_stem(source)?,
        chrono::Utc::now(),
    )
    .map_err(|error| {
        carry_error(format!(
            "registering {} with Gemini: {error}",
            project.display()
        ))
    })?
    .parent()
    .map(Path::to_path_buf)
    .ok_or_else(|| carry_error("Gemini's session path has no chats directory".to_string()))?;
    let destination = chats_dir.join(file_name);
    let bytes = std::fs::read(source).map_err(|error| io_error("reading", source, error))?;
    install_session_file(&destination, &bytes)?;
    Ok(destination)
}

/// Carry a Grok Build session into `grok_home` (the `GROK_HOME` Grok runs
/// with) for a launch in `cwd`.
///
/// `grok --resume <id>` finds the session directory
/// `<grok_home>/sessions/<encoded cwd>/<id>/`. `source` is its
/// `chat_history.jsonl`; the directory's files are copied with `summary.json`
/// recording `cwd`. A destination whose history continues the seeded one was
/// carried and resumed before, and is kept as Grok left it.
pub fn carry_grok_session(source: &Path, grok_home: &Path, cwd: &Path) -> AgentResult<PathBuf> {
    let source_dir = source
        .parent()
        .ok_or_else(|| carry_error(format!("{} has no session directory", source.display())))?;
    let session_id = source_dir
        .file_name()
        .ok_or_else(|| carry_error(format!("{} names no session", source_dir.display())))?;
    let source_name = source.file_name().unwrap_or_default();
    let destination_dir = grok_home
        .join("sessions")
        .join(ah_core::agent_paths::grok_project_dir_name(cwd))
        .join(session_id);
    let history = std::fs::read(source).map_err(|error| io_error("reading", source, error))?;
    let destination = destination_dir.join(source_name);
    match std::fs::read(&destination) {
        Ok(existing) if existing.starts_with(&history) => return Ok(destination),
        Ok(_) => {
            return Err(carry_error(format!(
                "{} already holds a different session",
                destination.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("reading", &destination, error)),
    }
    let entries =
        std::fs::read_dir(source_dir).map_err(|error| io_error("listing", source_dir, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| io_error("listing", source_dir, error))?;
        let file_type = entry
            .file_type()
            .map_err(|error| io_error("inspecting", &entry.path(), error))?;
        if !file_type.is_file() || entry.file_name() == source_name {
            continue;
        }
        let mut bytes = std::fs::read(entry.path())
            .map_err(|error| io_error("reading", &entry.path(), error))?;
        if entry.file_name() == "summary.json" {
            if let Ok(mut summary) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if summary.get("info").is_some_and(serde_json::Value::is_object) {
                    summary["info"]["cwd"] =
                        serde_json::Value::String(cwd.to_string_lossy().into());
                    bytes = serde_json::to_vec_pretty(&summary).expect("JSON serializes");
                }
            }
        }
        let target = destination_dir.join(entry.file_name());
        if !target.exists() {
            install_session_file(&target, &bytes)?;
        }
    }
    // The history last: its presence marks the session as carried.
    install_session_file(&destination, &history)?;
    Ok(destination)
}

/// How long to wait for another goose process to release its session store.
const SQLITE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Carry the goose session in `source_db` (a fork's `sessions.db`, holding
/// that one session) into `sessions_db`, the store goose runs with, and
/// return its ID.
///
/// An absent store is created as a copy of the fork's, which goose migrates
/// like any store it opens. Into an existing one the session's `sessions` row
/// and its `messages` are imported in one `IMMEDIATE` transaction (waiting
/// out a running goose's lock), column by column for the columns both stores
/// have, so a store of another goose version takes them as long as every
/// column it requires is supplied. Other sessions are not touched, and a
/// session already in the store (carried on an earlier launch of the same
/// record, and perhaps continued since) is kept as it is.
///
/// Both files were written by an agent, so both are opened with the
/// untrusted-database hardening (`ah-foreign-sqlite`): the seed read-only, the
/// store read-write with `quick_check` before the import writes anything. The
/// hardened store connection cannot `ATTACH` the seed, so the rows are read
/// from the seed's connection and inserted with bound parameters. The store is
/// opened as it is, honouring its locks and its `-wal` file, so a store a
/// running goose keeps in WAL mode is written consistently with it.
pub fn carry_goose_session(source_db: &Path, sessions_db: &Path) -> AgentResult<String> {
    use ah_foreign_sqlite::{
        ForeignOpenOptions, ForeignWriteOptions, open_foreign_sqlite,
        open_foreign_sqlite_read_write,
    };
    use rusqlite::OptionalExtension;

    let sqlite_error = |what: &str, error: rusqlite::Error| {
        carry_error(format!("{what} (goose session store): {error}"))
    };
    let source = open_foreign_sqlite(source_db, ForeignOpenOptions::new()).map_err(|error| {
        carry_error(format!(
            "opening the seeded session (goose session store): {error}"
        ))
    })?;
    let session_id: String = source
        .query_row(
            "SELECT id FROM sessions ORDER BY updated_at DESC, created_at DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .map_err(|error| sqlite_error("reading the seeded session", error))?;

    let parent = sessions_db
        .parent()
        .ok_or_else(|| carry_error(format!("{} has no parent directory", sessions_db.display())))?;
    std::fs::create_dir_all(parent).map_err(|error| io_error("creating", parent, error))?;
    if !sessions_db.exists() {
        let mut temp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|error| io_error("creating a file in", parent, error))?;
        let mut reader = std::fs::File::open(source_db)
            .map_err(|error| io_error("reading", source_db, error))?;
        std::io::copy(&mut reader, &mut temp)
            .map_err(|error| io_error("copying", source_db, error))?;
        match temp.persist_noclobber(sessions_db) {
            Ok(_) => return Ok(session_id),
            // Created concurrently: import into it below.
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error("installing", sessions_db, error.error)),
        }
    }

    let mut store = open_foreign_sqlite_read_write(
        sessions_db,
        ForeignWriteOptions::new().busy_timeout(SQLITE_BUSY_TIMEOUT),
    )
    .map_err(|error| carry_error(format!("opening the goose session store: {error}")))?;
    let tx = store
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|error| sqlite_error("locking", error))?;
    let present = tx
        .query_row(
            "SELECT 1 FROM main.sessions WHERE id = ?1",
            [&session_id],
            |_| Ok(()),
        )
        .optional()
        .map_err(|error| sqlite_error("looking the session up", error))?
        .is_some();
    if !present {
        // (table, column the store assigns itself, key selecting the
        // session's rows, order of the rows)
        for (table, skip, key, order) in [
            ("sessions", None, "id", ""),
            ("messages", Some("id"), "session_id", " ORDER BY id"),
        ] {
            let columns = shared_columns(&tx, &source, table, skip)?;
            let list = columns
                .iter()
                .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", ");
            let mut select = source
                .prepare(&format!(
                    "SELECT {list} FROM main.{table} WHERE {key} = ?1{order}"
                ))
                .map_err(|error| sqlite_error(&format!("reading the seeded {table}"), error))?;
            let rows = select
                .query_map([&session_id], |row| {
                    (0..columns.len())
                        .map(|index| row.get::<_, rusqlite::types::Value>(index))
                        .collect::<Result<Vec<_>, _>>()
                })
                .map_err(|error| sqlite_error(&format!("reading the seeded {table}"), error))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| sqlite_error(&format!("reading the seeded {table}"), error))?;
            let placeholders = (1..=columns.len())
                .map(|index| format!("?{index}"))
                .collect::<Vec<_>>()
                .join(", ");
            let mut insert = tx
                .prepare(&format!(
                    "INSERT INTO main.{table} ({list}) VALUES ({placeholders})"
                ))
                .map_err(|error| sqlite_error(&format!("importing {table}"), error))?;
            for row in &rows {
                insert
                    .execute(rusqlite::params_from_iter(row.iter()))
                    .map_err(|error| sqlite_error(&format!("importing {table}"), error))?;
            }
        }
    }
    tx.commit().map_err(|error| sqlite_error("committing", error))?;
    Ok(session_id)
}

/// The columns of `table` that the store and the seeded session both have,
/// minus `skip`; an error when the store requires a column (NOT NULL, no
/// default) the seeded session cannot supply.
fn shared_columns(
    store: &rusqlite::Connection,
    seeded: &rusqlite::Connection,
    table: &str,
    skip: Option<&str>,
) -> AgentResult<Vec<String>> {
    let columns = |conn: &rusqlite::Connection| -> AgentResult<Vec<(String, bool)>> {
        let mut statement = conn
            .prepare(&format!("PRAGMA main.table_info({table})"))
            .map_err(|error| carry_error(format!("reading the {table} columns: {error}")))?;
        let rows = statement
            .query_map([], |row| {
                let name: String = row.get(1)?;
                let not_null: bool = row.get(3)?;
                let default: Option<String> = row.get(4)?;
                let primary_key: i64 = row.get(5)?;
                Ok((name, not_null && default.is_none() && primary_key == 0))
            })
            .map_err(|error| carry_error(format!("reading the {table} columns: {error}")))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| carry_error(format!("reading the {table} columns: {error}")))
    };
    let store = columns(store)?;
    let seeded: std::collections::HashSet<String> =
        columns(seeded)?.into_iter().map(|(name, _)| name).collect();
    if store.is_empty() {
        return Err(carry_error(format!(
            "the goose session store has no {table} table"
        )));
    }
    let mut shared = Vec::new();
    for (name, required) in store {
        if Some(name.as_str()) == skip {
            continue;
        }
        if seeded.contains(&name) {
            shared.push(name);
        } else if required {
            return Err(carry_error(format!(
                "the goose session store requires {table}.{name}, which the seeded session \
                 does not have"
            )));
        }
    }
    Ok(shared)
}

/// The session in an opencode `opencode.db` (a fork's, holding that one
/// session) as an `opencode export` document, with its ID.
///
/// opencode keeps a session as `session`, `message` and `part` rows, the
/// latter two with their content in a `data` JSON column; an export is the
/// session's info and each message's info and parts, with the IDs folded back
/// into them. `opencode import <file>` takes it into the store of the home it
/// runs with (its own schema, migrations and locking), assigning the session to
/// the project and directory it runs in, upserting the session and adding only
/// missing messages and parts, so other sessions are untouched and a session
/// continued since an earlier import keeps its later turns.
pub fn opencode_import_document(source_db: &Path) -> AgentResult<(String, serde_json::Value)> {
    use serde_json::{Map, Value, json};

    let sqlite_error = |what: &str, error: rusqlite::Error| {
        carry_error(format!("{what} (opencode session store): {error}"))
    };
    // The seeded store was written by the agent: open it with the
    // untrusted-database hardening (`ah-foreign-sqlite`).
    let source = ah_foreign_sqlite::open_foreign_sqlite(
        source_db,
        ah_foreign_sqlite::ForeignOpenOptions::new(),
    )
    .map_err(|error| {
        carry_error(format!(
            "opening the seeded session (opencode session store): {error}"
        ))
    })?;
    let (id, project_id, slug, directory, title, version, created, updated): (
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        i64,
    ) = source
        .query_row(
            "SELECT id, project_id, slug, directory, title, version, time_created, time_updated \
             FROM session ORDER BY time_updated DESC, time_created DESC, id DESC LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .map_err(|error| sqlite_error("reading the seeded session", error))?;

    let object = |data: &str, what: &str| -> AgentResult<Map<String, Value>> {
        match serde_json::from_str::<Value>(data) {
            Ok(Value::Object(object)) => Ok(object),
            _ => Err(carry_error(format!(
                "the seeded {what} data is not a JSON object"
            ))),
        }
    };
    let mut message_statement = source
        .prepare("SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created, id")
        .map_err(|error| sqlite_error("reading messages", error))?;
    let message_rows = message_statement
        .query_map([&id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|error| sqlite_error("reading messages", error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| sqlite_error("reading messages", error))?;
    let mut part_statement = source
        .prepare("SELECT id, data FROM part WHERE message_id = ?1 ORDER BY time_created, id")
        .map_err(|error| sqlite_error("reading parts", error))?;
    let mut messages = Vec::with_capacity(message_rows.len());
    for (message_id, data) in message_rows {
        let mut info = object(&data, "message")?;
        info.insert("id".to_string(), json!(message_id));
        info.insert("sessionID".to_string(), json!(id));
        let part_rows = part_statement
            .query_map([&message_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| sqlite_error("reading parts", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| sqlite_error("reading parts", error))?;
        let mut parts = Vec::with_capacity(part_rows.len());
        for (part_id, data) in part_rows {
            let mut part = object(&data, "part")?;
            part.insert("id".to_string(), json!(part_id));
            part.insert("sessionID".to_string(), json!(id));
            part.insert("messageID".to_string(), json!(message_id));
            parts.push(Value::Object(part));
        }
        messages.push(json!({ "info": Value::Object(info), "parts": parts }));
    }
    let document = json!({
        "info": {
            "id": id,
            "slug": slug,
            "projectID": project_id,
            "directory": directory,
            "title": title,
            "version": version,
            "time": { "created": created, "updated": updated },
        },
        "messages": messages,
    });
    Ok((id, document))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn lines(bytes: &[u8]) -> Vec<serde_json::Value> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|line| serde_json::from_str(line).expect("JSON line"))
            .collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn install_creates_keeps_a_continuation_and_refuses_other_content() {
        let temp = tempfile::tempdir().expect("tempdir");
        let destination = temp.path().join("a/b/session.jsonl");
        install_session_file(&destination, b"one\n").expect("created");
        assert_eq!(std::fs::read(&destination).expect("read"), b"one\n");
        install_session_file(&destination, b"one\n").expect("same content");
        std::fs::write(&destination, b"one\ntwo\n").expect("continued");
        install_session_file(&destination, b"one\n").expect("a continuation is kept");
        assert_eq!(std::fs::read(&destination).expect("read"), b"one\ntwo\n");
        std::fs::write(&destination, b"other\n").expect("other");
        let refused = install_session_file(&destination, b"one\n");
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(std::fs::read(&destination).expect("read"), b"other\n");
    }

    /// `--resume-session-file` takes only a file inside the launch's working
    /// directory: not one outside it, not one reached through `..`, and not
    /// one inside it that is a symlink to a file outside.
    #[test]
    #[serial_test::parallel(env)]
    fn a_seeded_session_file_outside_the_workspace_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("ws");
        let inside = workspace.join(".claude/projects/p/abc.jsonl");
        std::fs::create_dir_all(inside.parent().expect("parent")).expect("dirs");
        std::fs::write(&inside, "{}\n").expect("inside");
        let outside = temp.path().join("secret.jsonl");
        std::fs::write(&outside, "{}\n").expect("outside");

        let accepted = check_seeded_session_file(&inside, &workspace).expect("inside");
        assert_eq!(accepted, dunce::canonicalize(&inside).expect("canonical"));

        for refused in [
            outside.clone(),
            workspace.join("../secret.jsonl"),
            workspace.join(".claude/../../secret.jsonl"),
            workspace.clone(),
            PathBuf::from("ws/.claude/projects/p/abc.jsonl"),
        ] {
            let result = check_seeded_session_file(&refused, &workspace);
            assert!(result.is_err(), "{}: {result:?}", refused.display());
        }

        #[cfg(unix)]
        {
            let link = workspace.join(".claude/projects/p/link.jsonl");
            std::os::unix::fs::symlink(&outside, &link).expect("symlink");
            let result = check_seeded_session_file(&link, &workspace);
            assert!(
                result.is_err(),
                "a symlink out of the workspace: {result:?}"
            );
        }
    }

    /// A resumed Claude Code session goes where the agent reads its
    /// configuration: an isolated home's `.claude` even when the launcher
    /// inherited a `CLAUDE_CONFIG_DIR` (the agent does not get it), the
    /// launch's own `CLAUDE_CONFIG_DIR` when it names one, and for a host
    /// home the inherited one.
    #[test]
    #[serial_test::serial(env)]
    fn a_resumed_claude_session_goes_to_the_config_dir_the_agent_reads() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("agents/claude");
        let operator = temp.path().join("operator/.claude");
        let previous = std::env::var_os("CLAUDE_CONFIG_DIR");
        // SAFETY: serialised with every other env-mutating test (`serial(env)`).
        unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", &operator) };
        let mut config = AgentLaunchConfig::new(&home);
        config.home_dir = home.clone();
        let isolated = claude_config_dir(&config, true);
        let host = claude_config_dir(&config, false);
        config.env_vars.push((
            "CLAUDE_CONFIG_DIR".to_string(),
            temp.path().join("launch").display().to_string(),
        ));
        let launch = claude_config_dir(&config, true);
        // SAFETY: as above.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("CLAUDE_CONFIG_DIR", value),
                None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
            }
        }
        assert_eq!(isolated, home.join(".claude"));
        assert_eq!(host, operator);
        assert_eq!(launch, temp.path().join("launch"));
    }

    /// The adapters re-check the path they are handed: `..` components are
    /// refused, and a Codex rollout's destination below `sessions/` is built
    /// from plain names only.
    #[test]
    #[serial_test::parallel(env)]
    fn traversal_in_the_seeded_session_path_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let source = temp.path().join("ws/.codex/sessions/rollout-x.jsonl");
        std::fs::create_dir_all(source.parent().expect("parent")).expect("dirs");
        std::fs::write(&source, "{}\n").expect("source");
        let dotted = temp.path().join("ws/.codex/sessions/../sessions/rollout-x.jsonl");
        let config = AgentLaunchConfig::new(temp.path()).resumed_session_file(Some(dotted.clone()));
        assert!(seeded_session_file(&config).is_err());

        // A `..` after the last `sessions` would climb out of the Codex home.
        std::fs::write(temp.path().join("escape.jsonl"), "{}\n").expect("escape");
        let climbing = temp.path().join("ws/.codex/sessions/../../../escape.jsonl");
        let codex_home = temp.path().join("deep/agent-home/.codex");
        let escaped = carry_codex_rollout(&climbing, &codex_home);
        assert!(escaped.is_err(), "{escaped:?}");
        assert!(!temp.path().join("deep/escape.jsonl").exists());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_session_lands_under_the_slug_of_the_launch_cwd_with_that_cwd_recorded() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("work space");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let id = "0b5c3f2e-6a1d-4c2b-9f8e-3d7a1e5b9c40";
        let source = workspace.join(format!(".claude/projects/x/{id}.jsonl"));
        std::fs::create_dir_all(source.parent().expect("parent")).expect("dirs");
        std::fs::write(
            &source,
            format!(
                "{{\"type\":\"user\",\"cwd\":\"/elsewhere\",\"sessionId\":\"{id}\"}}\n\
                 {{\"type\":\"summary\",\"summary\":\"no cwd\"}}\n"
            ),
        )
        .expect("source");
        let claude_dir = temp.path().join("agent-home/.claude");

        let carried = carry_claude_session(&source, &claude_dir, &workspace).expect("carried");

        let physical = dunce::canonicalize(&workspace).expect("canonical");
        assert_eq!(
            carried,
            claude_dir
                .join("projects")
                .join(ah_core::agent_paths::claude_project_dir_name(&physical))
                .join(format!("{id}.jsonl"))
        );
        let records = lines(&std::fs::read(&carried).expect("read"));
        assert_eq!(records[0]["cwd"], physical.to_string_lossy().as_ref());
        assert_eq!(records[0]["sessionId"], id);
        assert!(records[1].get("cwd").is_none());
        // Carrying again (a relaunch of the same record) is a no-op.
        carry_claude_session(&source, &claude_dir, &workspace).expect("again");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qwen_session_lands_in_the_project_chats_of_the_launch_cwd() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let source = workspace.join(".qwen/projects/p/chats/abc.jsonl");
        std::fs::create_dir_all(source.parent().expect("parent")).expect("dirs");
        std::fs::write(&source, "{\"cwd\":\"/old\",\"sessionId\":\"abc\"}\n").expect("source");
        let home = temp.path().join("home");

        let carried = carry_qwen_session(&source, &home, &workspace).expect("carried");

        assert_eq!(
            carried,
            home.join(".qwen/projects")
                .join(ah_core::agent_paths::qwen_project_dir_name(&workspace))
                .join("chats/abc.jsonl")
        );
        assert_eq!(
            lines(&std::fs::read(&carried).expect("read"))[0]["cwd"],
            workspace.to_string_lossy().as_ref()
        );
        let physical = dunce::canonicalize(&workspace).expect("canonical");
        let under_physical = home
            .join(".qwen/projects")
            .join(ah_core::agent_paths::qwen_project_dir_name(&physical))
            .join("chats/abc.jsonl");
        assert!(under_physical.is_file());
        assert_eq!(
            lines(&std::fs::read(&under_physical).expect("read"))[0]["cwd"],
            physical.to_string_lossy().as_ref()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_rollout_keeps_its_path_below_sessions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let relative =
            "2026/10/18/rollout-2026-10-18T10-00-00-0199f1c2-0000-7000-8000-000000000001.jsonl";
        let source = temp.path().join("ws/.codex/sessions").join(relative);
        std::fs::create_dir_all(source.parent().expect("parent")).expect("dirs");
        std::fs::write(&source, "{\"type\":\"session_meta\"}\n").expect("source");
        let codex_home = temp.path().join("agent-home/.codex");
        std::fs::create_dir_all(codex_home.join("sessions")).expect("home");
        std::fs::write(codex_home.join("auth.json"), "{}").expect("credentials");

        let carried = carry_codex_rollout(&source, &codex_home).expect("carried");

        assert_eq!(carried, codex_home.join("sessions").join(relative));
        assert_eq!(
            std::fs::read(&carried).expect("read"),
            std::fs::read(&source).expect("read")
        );
        assert_eq!(
            std::fs::read_to_string(codex_home.join("auth.json")).expect("auth"),
            "{}"
        );
        // A rollout already in place (the same file through the fork's own
        // CODEX_HOME) is not copied onto itself.
        let in_place = carry_codex_rollout(&carried, &codex_home).expect("in place");
        assert_eq!(in_place, carried);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_session_is_registered_for_the_launch_cwd_beside_other_projects() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let source = workspace.join(".gemini/tmp/ws/chats/session-2026-10-18T10-00-abcdef12.jsonl");
        std::fs::create_dir_all(source.parent().expect("parent")).expect("dirs");
        std::fs::write(&source, "{\"sessionId\":\"abcdef12-0000\"}\n").expect("source");
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".gemini")).expect("home");
        std::fs::write(
            home.join(".gemini/projects.json"),
            "{\"projects\":{\"/some/other/project\":\"project\"}}",
        )
        .expect("registry");

        let carried = carry_gemini_session(&source, &home, &workspace).expect("carried");

        assert_eq!(carried.file_name(), source.file_name());
        let registry: serde_json::Value = serde_json::from_slice(
            &std::fs::read(home.join(".gemini/projects.json")).expect("registry"),
        )
        .expect("JSON");
        let key = ah_core::agent_paths::gemini_project_key(&workspace);
        let slug = registry["projects"][&key].as_str().expect("registered");
        assert_eq!(registry["projects"]["/some/other/project"], "project");
        assert_eq!(
            carried,
            home.join(".gemini/tmp")
                .join(slug)
                .join("chats")
                .join(source.file_name().unwrap())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn grok_session_directory_is_copied_with_its_cwd() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("ws");
        let id = "0199f1c2-0000-7000-8000-000000000003";
        let source_dir = workspace
            .join(".grok/sessions")
            .join(ah_core::agent_paths::grok_project_dir_name(&workspace))
            .join(id);
        std::fs::create_dir_all(&source_dir).expect("dirs");
        let source = source_dir.join("chat_history.jsonl");
        std::fs::write(&source, "{\"type\":\"user\"}\n").expect("history");
        std::fs::write(
            source_dir.join("summary.json"),
            "{\"info\":{\"id\":\"x\",\"cwd\":\"/old\"}}",
        )
        .expect("summary");
        std::fs::write(source_dir.join("updates.jsonl"), "").expect("updates");
        let grok_home = temp.path().join("home/.grok");

        let carried = carry_grok_session(&source, &grok_home, &workspace).expect("carried");

        let destination_dir = grok_home
            .join("sessions")
            .join(ah_core::agent_paths::grok_project_dir_name(&workspace))
            .join(id);
        assert_eq!(carried, destination_dir.join("chat_history.jsonl"));
        let summary: serde_json::Value = serde_json::from_slice(
            &std::fs::read(destination_dir.join("summary.json")).expect("summary"),
        )
        .expect("JSON");
        assert_eq!(summary["info"]["cwd"], workspace.to_string_lossy().as_ref());
        assert!(destination_dir.join("updates.jsonl").is_file());
        // Grok continued the session since: carrying again keeps its state.
        std::fs::write(&carried, "{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n")
            .expect("continued");
        std::fs::write(destination_dir.join("summary.json"), "{}").expect("rewritten");
        carry_grok_session(&source, &grok_home, &workspace).expect("again");
        assert_eq!(
            std::fs::read(destination_dir.join("summary.json")).expect("summary"),
            b"{}"
        );
    }

    fn goose_store(path: &Path, sessions: &[(&str, &[&str])]) {
        let conn = rusqlite::Connection::open(path).expect("open");
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', \
                 working_dir TEXT NOT NULL, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, \
                 updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, \
                 session_id TEXT NOT NULL REFERENCES sessions(id), role TEXT NOT NULL, \
                 content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL);",
        )
        .expect("schema");
        for (id, messages) in sessions {
            conn.execute(
                "INSERT INTO sessions (id, working_dir) VALUES (?1, '/ws')",
                [id],
            )
            .expect("session");
            for (index, text) in messages.iter().enumerate() {
                conn.execute(
                    "INSERT INTO messages (session_id, role, content_json, created_timestamp) \
                     VALUES (?1, 'user', ?2, ?3)",
                    rusqlite::params![id, text, index as i64],
                )
                .expect("message");
            }
        }
    }

    fn goose_messages(path: &Path, id: &str) -> Vec<String> {
        let conn = rusqlite::Connection::open(path).expect("open");
        let mut statement = conn
            .prepare("SELECT content_json FROM messages WHERE session_id = ?1 ORDER BY id")
            .expect("prepare");
        statement
            .query_map([id], |row| row.get(0))
            .expect("query")
            .collect::<Result<Vec<String>, _>>()
            .expect("rows")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn goose_session_is_imported_beside_the_stores_other_sessions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let seeded = temp.path().join("seeded.db");
        goose_store(&seeded, &[("20261018_1000000001", &["a", "b"])]);

        // No store yet: the fork's becomes it.
        let fresh = temp.path().join("fresh/sessions/sessions.db");
        assert_eq!(
            carry_goose_session(&seeded, &fresh).expect("carried"),
            "20261018_1000000001"
        );
        assert_eq!(goose_messages(&fresh, "20261018_1000000001"), ["a", "b"]);

        // A store in use: the session's rows join the others'.
        let store = temp.path().join("store/sessions.db");
        std::fs::create_dir_all(store.parent().expect("parent")).expect("dirs");
        goose_store(&store, &[("20261018_1", &["mine"])]);
        carry_goose_session(&seeded, &store).expect("imported");
        assert_eq!(goose_messages(&store, "20261018_1"), ["mine"]);
        assert_eq!(goose_messages(&store, "20261018_1000000001"), ["a", "b"]);

        // Continued since: carrying again keeps the continuation.
        rusqlite::Connection::open(&store)
            .expect("open")
            .execute(
                "INSERT INTO messages (session_id, role, content_json, created_timestamp) \
                 VALUES ('20261018_1000000001', 'assistant', 'c', 9)",
                [],
            )
            .expect("continue");
        carry_goose_session(&seeded, &store).expect("again");
        assert_eq!(
            goose_messages(&store, "20261018_1000000001"),
            ["a", "b", "c"]
        );
    }

    /// SDS2: the store goose runs with is in WAL use by a running goose (its
    /// own connection open, a session it wrote still in the WAL, not
    /// checkpointed). The carry, through the hardened read-write open, sees
    /// that session, imports the seeded one beside it, and goose's open
    /// connection sees the import.
    #[test]
    #[serial_test::parallel(env)]
    fn goose_session_is_imported_into_a_store_in_wal_use() {
        let temp = tempfile::tempdir().expect("tempdir");
        let seeded = temp.path().join("seeded.db");
        goose_store(&seeded, &[("20261020_1000000001", &["a", "b"])]);
        let store = temp.path().join("store/sessions.db");
        std::fs::create_dir_all(store.parent().expect("parent")).expect("dirs");
        goose_store(&store, &[]);

        let goose = rusqlite::Connection::open(&store).expect("goose's connection");
        let mode: String =
            goose.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)).expect("WAL");
        assert_eq!(mode, "wal");
        goose
            .query_row("PRAGMA wal_autocheckpoint = 0", [], |_| Ok(()))
            .expect("keep goose's frames in the WAL");
        goose
            .execute_batch(
                "INSERT INTO sessions (id, working_dir) VALUES ('20261020_1', '/ws');
                 INSERT INTO messages (session_id, role, content_json, created_timestamp)
                     VALUES ('20261020_1', 'user', 'mine', 0);",
            )
            .expect("goose writes into the WAL");
        let wal = temp.path().join("store/sessions.db-wal");
        assert!(
            std::fs::metadata(&wal).expect("goose's WAL").len() > 0,
            "goose's session is in the WAL"
        );

        carry_goose_session(&seeded, &store).expect("imported into a store in WAL use");

        let in_goose = |id: &str| -> Vec<String> {
            let mut statement = goose
                .prepare("SELECT content_json FROM messages WHERE session_id = ?1 ORDER BY id")
                .expect("prepare");
            statement
                .query_map([id], |row| row.get(0))
                .expect("query")
                .collect::<Result<Vec<String>, _>>()
                .expect("rows")
        };
        assert_eq!(in_goose("20261020_1"), ["mine"]);
        assert_eq!(in_goose("20261020_1000000001"), ["a", "b"]);
    }

    /// SDS2: the carry writes into the store through the hardened read-write
    /// open. A planted trigger on the store's `sessions` that calls
    /// `sqlcipher_export()` is refused under `trusted_schema = OFF` and nothing
    /// is imported; a plain open would fire it (see
    /// [`crate::test_support::plant_unsafe_trigger`]). A store that is not a
    /// database is refused by `quick_check` and left unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn goose_carry_writes_the_store_through_hardened_open() {
        let temp = tempfile::tempdir().expect("tempdir");
        let seeded = temp.path().join("seeded.db");
        goose_store(&seeded, &[("20261020_1000000001", &["a"])]);

        let store = temp.path().join("planted/sessions.db");
        std::fs::create_dir_all(store.parent().expect("parent")).expect("dirs");
        goose_store(&store, &[]);
        crate::test_support::plant_unsafe_trigger(&store, "sessions", "INSERT");
        let refused = carry_goose_session(&seeded, &store);
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.to_string().contains("unsafe use of sqlcipher_export")),
            "{refused:?}"
        );
        assert!(goose_messages(&store, "20261020_1000000001").is_empty());

        let not_a_database = temp.path().join("not-a-database/sessions.db");
        std::fs::create_dir_all(not_a_database.parent().expect("parent")).expect("dirs");
        let bytes = b"invented non-database bytes ".repeat(300);
        std::fs::write(&not_a_database, &bytes).expect("write");
        let refused = carry_goose_session(&seeded, &not_a_database);
        assert!(
            refused.as_ref().is_err_and(|error| error.to_string().contains("quick_check")),
            "{refused:?}"
        );
        assert_eq!(
            std::fs::read(&not_a_database).expect("read"),
            bytes,
            "a refused store is left unchanged"
        );
    }

    /// Every row of `table` in `path`, every column as its stored value (the
    /// value carries its storage class), ordered by rowid.
    fn dump_table(path: &Path, table: &str) -> Vec<Vec<rusqlite::types::Value>> {
        let conn = rusqlite::Connection::open(path).expect("open");
        let mut statement =
            conn.prepare(&format!("SELECT * FROM {table} ORDER BY rowid")).expect("prepare");
        let width = statement.column_count();
        statement
            .query_map([], |row| {
                (0..width).map(|index| row.get::<_, rusqlite::types::Value>(index)).collect()
            })
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows")
    }

    /// SDS2 review: the carry used to import with `ATTACH` and
    /// `INSERT … SELECT`; it now reads the seed on its own connection and
    /// inserts with bound parameters. The old statements are the oracle: on
    /// two copies of the same store, the old import and `carry_goose_session`
    /// must leave identical `sessions` and `messages` tables, every column and
    /// storage class included. The fixture exercises what a column-by-column
    /// copy can get wrong: NULL, REAL, BLOB and numeric-text values (converted
    /// by the store's column affinity in both), a column only the seed has
    /// (not copied), a column only the store has (its default), and the
    /// store's own `messages.id` sequence. The oracle is a plain connection
    /// because it re-creates the pre-SDS2 code; nothing here is planted.
    #[test]
    #[serial_test::parallel(env)]
    fn goose_carry_matches_the_attach_import_it_replaced() {
        use rusqlite::types::Value;

        let temp = tempfile::tempdir().expect("tempdir");
        let seeded = temp.path().join("seeded.db");
        rusqlite::Connection::open(&seeded)
            .and_then(|conn| {
                conn.execute_batch(
                    "CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', \
                         working_dir TEXT NOT NULL, metadata TEXT, total_tokens INTEGER, \
                         seed_only TEXT, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, \
                         updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
                     CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, \
                         session_id TEXT NOT NULL, role TEXT NOT NULL, \
                         content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL, \
                         tokens REAL, seed_only TEXT);
                     INSERT INTO sessions (id, name, working_dir, metadata, total_tokens, \
                         seed_only, created_at, updated_at) VALUES ('20261020_1000000001', \
                         'invented', '/ws', NULL, '42', 'dropped', '2026-10-20 10:00:00', \
                         '2026-10-20 10:05:00');
                     INSERT INTO sessions (id, working_dir, updated_at) \
                         VALUES ('20261019_9', '/other', '2026-10-19 00:00:00');
                     INSERT INTO messages (session_id, role, content_json, created_timestamp, \
                         tokens, seed_only) VALUES
                         ('20261020_1000000001', 'user', 'first', 1, 1.5, 'x'),
                         ('20261019_9', 'user', 'not carried', 2, NULL, NULL),
                         ('20261020_1000000001', 'assistant', X'00FF10', '3', NULL, 'y'),
                         ('20261020_1000000001', 'user', 'third', 4.25, 7, NULL);",
                )
            })
            .expect("seed fixture");

        let store = temp.path().join("store/sessions.db");
        std::fs::create_dir_all(store.parent().expect("parent")).expect("dirs");
        rusqlite::Connection::open(&store)
            .and_then(|conn| {
                conn.execute_batch(
                    "CREATE TABLE sessions (id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', \
                         working_dir TEXT NOT NULL, metadata TEXT, total_tokens INTEGER, \
                         store_only INTEGER NOT NULL DEFAULT 7, \
                         created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, \
                         updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP);
                     CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, \
                         session_id TEXT NOT NULL, role TEXT NOT NULL, \
                         content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL, \
                         tokens REAL, store_only TEXT DEFAULT 'kept');
                     INSERT INTO sessions (id, working_dir, created_at, updated_at) \
                         VALUES ('20261018_1', '/ws', '2026-10-18 00:00:00', \
                         '2026-10-18 00:00:00');
                     INSERT INTO messages (session_id, role, content_json, created_timestamp) \
                         VALUES ('20261018_1', 'user', 'mine', 0);",
                )
            })
            .expect("store fixture");
        let oracle = temp.path().join("oracle/sessions.db");
        std::fs::create_dir_all(oracle.parent().expect("parent")).expect("dirs");
        std::fs::copy(&store, &oracle).expect("copy the store for the oracle");

        // The pre-SDS2 import, verbatim in its statements.
        {
            let mut conn = rusqlite::Connection::open(&oracle).expect("oracle open");
            conn.execute("ATTACH DATABASE ?1 AS seeded", [seeded.to_string_lossy()])
                .expect("oracle attach");
            let tx = conn.transaction().expect("oracle tx");
            for (table, skip, key, order) in [
                ("sessions", None, "id", ""),
                ("messages", Some("id"), "session_id", " ORDER BY id"),
            ] {
                let names = |schema: &str| -> Vec<String> {
                    let mut statement = tx
                        .prepare(&format!("PRAGMA {schema}.table_info({table})"))
                        .expect("columns");
                    statement
                        .query_map([], |row| row.get::<_, String>(1))
                        .expect("columns")
                        .collect::<Result<Vec<_>, _>>()
                        .expect("columns")
                };
                let seed_names = names("seeded");
                let list = names("main")
                    .into_iter()
                    .filter(|name| Some(name.as_str()) != skip && seed_names.contains(name))
                    .map(|name| format!("\"{name}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                tx.execute(
                    &format!(
                        "INSERT INTO main.{table} ({list}) SELECT {list} FROM seeded.{table} \
                         WHERE {key} = ?1{order}"
                    ),
                    ["20261020_1000000001"],
                )
                .expect("oracle import");
            }
            tx.commit().expect("oracle commit");
        }

        assert_eq!(
            carry_goose_session(&seeded, &store).expect("carried"),
            "20261020_1000000001"
        );
        for table in ["sessions", "messages"] {
            let carried = dump_table(&store, table);
            assert_eq!(
                carried,
                dump_table(&oracle, table),
                "{table}: the carry must match the ATTACH import"
            );
        }
        // The fixture really exercised the cases: storage classes after
        // affinity, the store-only defaults, and the seed's other session
        // left behind.
        let messages = dump_table(&store, "messages");
        assert_eq!(
            messages.len(),
            4,
            "the store's one message and the three carried"
        );
        assert_eq!(messages[2][3], Value::Blob(vec![0x00, 0xFF, 0x10]));
        assert_eq!(
            messages[2][4],
            Value::Integer(3),
            "'3' under INTEGER affinity"
        );
        assert_eq!(messages[3][4], Value::Real(4.25));
        assert_eq!(messages[1][5], Value::Real(1.5));
        assert_eq!(messages[3][5], Value::Real(7.0), "7 under REAL affinity");
        assert_eq!(messages[1][6], Value::Text("kept".to_string()));
        let sessions = dump_table(&store, "sessions");
        assert_eq!(sessions.len(), 2, "the seed's other session is not carried");
        assert_eq!(sessions[1][3], Value::Null);
        assert_eq!(sessions[1][4], Value::Integer(42));
        assert_eq!(sessions[1][5], Value::Integer(7), "store-only default");
        assert_eq!(
            sessions[1][7],
            Value::Text("2026-10-20 10:05:00".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn goose_store_requiring_a_column_the_seed_lacks_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let seeded = temp.path().join("seeded.db");
        goose_store(&seeded, &[("20261018_1000000001", &["a"])]);
        let store = temp.path().join("store.db");
        goose_store(&store, &[]);
        rusqlite::Connection::open(&store)
            .expect("open")
            .execute_batch(
                "DROP TABLE messages; DROP TABLE sessions; \
                 CREATE TABLE sessions (id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
                     required_new TEXT NOT NULL); \
                 CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, \
                     role TEXT NOT NULL, content_json TEXT NOT NULL, \
                     created_timestamp INTEGER NOT NULL);",
            )
            .expect("schema");
        let refused = carry_goose_session(&seeded, &store);
        assert!(
            refused.as_ref().is_err_and(|error| error.to_string().contains("required_new")),
            "{refused:?}"
        );
        assert!(goose_messages(&store, "20261018_1000000001").is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn opencode_document_folds_the_ids_back_into_the_rows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("opencode.db");
        let conn = rusqlite::Connection::open(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, \
                 slug TEXT NOT NULL, directory TEXT NOT NULL, title TEXT NOT NULL, \
                 version TEXT NOT NULL, time_created INTEGER NOT NULL, \
                 time_updated INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL, \
                 session_id TEXT NOT NULL, time_created INTEGER NOT NULL, \
                 time_updated INTEGER NOT NULL, data TEXT NOT NULL);
             INSERT INTO session VALUES ('ses_1', 'global', 'ah-resume', '/ws', 't', '0.0.0', 5, 6);
             INSERT INTO message VALUES ('msg_1', 'ses_1', 7, 7, '{\"role\":\"user\"}');
             INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_1', 8, 8, '{\"type\":\"text\",\"text\":\"hi\"}');",
        )
        .expect("rows");
        drop(conn);

        let (id, document) = opencode_import_document(&db).expect("document");

        assert_eq!(id, "ses_1");
        assert_eq!(document["info"]["id"], "ses_1");
        assert_eq!(document["info"]["directory"], "/ws");
        assert_eq!(document["info"]["time"]["created"], 5);
        let message = &document["messages"][0];
        assert_eq!(message["info"]["id"], "msg_1");
        assert_eq!(message["info"]["sessionID"], "ses_1");
        assert_eq!(message["info"]["role"], "user");
        assert_eq!(message["parts"][0]["id"], "prt_1");
        assert_eq!(message["parts"][0]["messageID"], "msg_1");
        assert_eq!(message["parts"][0]["text"], "hi");
    }

    /// The lost execution's transcript, as Claude Code writes one: the prompt,
    /// a record of another kind, a tool call and its result.
    fn lost_claude_transcript(cwd: &Path) -> String {
        let cwd = cwd.to_string_lossy();
        [
            json!({"type": "user", "sessionId": "lost", "cwd": cwd,
                "message": {"role": "user", "content": "Read a.txt, then report."}}),
            json!({"type": "attachment", "sessionId": "lost", "cwd": cwd}),
            json!({"type": "assistant", "sessionId": "lost", "cwd": cwd,
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_0000", "name": "Read", "input": {}}]}}),
            json!({"type": "user", "sessionId": "lost", "cwd": cwd,
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_0000", "content": "a"}]}}),
        ]
        .iter()
        .map(|record| format!("{record}\n"))
        .collect()
    }

    /// A seed written from the recorded history: user messages and, when
    /// given, the tool call with its result.
    fn seed_file(dir: &Path, users: &[&str], with_call: bool) -> PathBuf {
        let mut records: Vec<Value> = users
            .iter()
            .map(|text| json!({"type": "user", "message": {"role": "user", "content": text}}))
            .collect();
        if with_call {
            records.push(
                json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_0000", "name": "Read", "input": {}}]}}),
            );
            records.push(
                json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_0000", "content": "a"}]}}),
            );
        }
        let path = dir.join("seed.jsonl");
        std::fs::write(
            &path,
            records.iter().map(|record| format!("{record}\n")).collect::<String>(),
        )
        .expect("seed");
        path
    }

    struct Recovery {
        _temp: tempfile::TempDir,
        claude_dir: PathBuf,
        lost: PathBuf,
        cwd: PathBuf,
        dir: PathBuf,
        /// The lost execution's own transcript, attributed to it.
        own: PathBuf,
        /// An unrelated, older and longer conversation under the same key:
        /// another session's, or the user's own in a host home.
        unrelated: PathBuf,
    }

    fn recovery_world() -> Recovery {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = dunce::canonicalize(temp.path()).expect("canonical");
        let lost = dir.join("lost worktree");
        let cwd = dir.join("branched worktree");
        std::fs::create_dir_all(&lost).expect("lost");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let claude_dir = dir.join("agent-home/.claude");
        let project = claude_dir
            .join("projects")
            .join(ah_core::agent_paths::claude_project_dir_name(&lost));
        std::fs::create_dir_all(&project).expect("project");
        let own = project.join("own.jsonl");
        std::fs::write(&own, lost_claude_transcript(&lost)).expect("own");
        let unrelated = project.join("unrelated.jsonl");
        let lines: String = (1..=6)
            .map(|n| {
                format!(
                    "{}\n",
                    json!({"type": "user", "sessionId": "other", "cwd": lost.to_string_lossy(),
                        "message": {"role": "user", "content": format!("UNRELATED TURN {n}")}})
                )
            })
            .collect();
        std::fs::write(&unrelated, lines).expect("unrelated");
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(&unrelated)
            .and_then(|file| file.set_modified(old))
            .expect("age the unrelated transcript");
        Recovery {
            _temp: temp,
            claude_dir,
            lost,
            cwd,
            dir,
            own,
            unrelated,
        }
    }

    fn recover(
        world: &Recovery,
        attributed: &[PathBuf],
        seed: Option<&Path>,
    ) -> Option<RecoveredClaudeSession> {
        recover_lost_claude_session(&world.claude_dir, &world.lost, attributed, seed, &world.cwd)
            .expect("recover")
    }

    /// No seed (the history held nothing): the lost execution's attributed
    /// transcript is installed under the relaunch's project key with a fresh
    /// ID, its records naming the relaunch's directory and that ID, although
    /// a longer unrelated transcript sits beside it.
    #[test]
    #[serial_test::parallel(env)]
    fn an_empty_history_recovers_the_attributed_transcript_not_a_longer_one() {
        let world = recovery_world();
        let recovered = recover(&world, std::slice::from_ref(&world.own), None)
            .expect("a transcript to recover");
        uuid::Uuid::parse_str(&recovered.session_id).expect("a session ID");
        assert_eq!(recovered.source, world.own);
        assert_eq!(
            recovered.path,
            world
                .claude_dir
                .join("projects")
                .join(ah_core::agent_paths::claude_project_dir_name(&world.cwd))
                .join(format!("{}.jsonl", recovered.session_id))
        );
        let records = lines(&std::fs::read(&recovered.path).expect("read"));
        assert_eq!(records.len(), 4);
        for record in &records {
            assert_eq!(record["cwd"], world.cwd.to_string_lossy().as_ref());
            assert_eq!(record["sessionId"], recovered.session_id.as_str());
        }
        assert_eq!(records[2]["message"]["content"][0]["id"], "toolu_0000");
        assert_eq!(
            std::fs::read_to_string(&world.own).expect("source"),
            lost_claude_transcript(&world.lost),
            "the lost transcript is left as it was"
        );
    }

    /// Without a positive attribution nothing is recovered, even with an
    /// empty history and transcripts under the lost directory's key: the
    /// unrelated longer one is never adopted.
    #[test]
    #[serial_test::parallel(env)]
    fn nothing_is_recovered_without_an_attribution() {
        let world = recovery_world();
        assert_eq!(recover(&world, &[], None), None);
        let seed = seed_file(&world.dir, &["Read a.txt, then report."], false);
        assert_eq!(recover(&world, &[], Some(&seed)), None);
    }

    /// An attributed transcript that is not under the lost directory's key
    /// (an earlier execution's, in another workspace), a missing one, or one
    /// with no conversation is not a candidate; the next attribution is.
    #[test]
    #[serial_test::parallel(env)]
    fn only_an_attributed_transcript_of_the_lost_directory_is_a_candidate() {
        let world = recovery_world();
        let elsewhere = world.claude_dir.join("projects/-elsewhere/earlier.jsonl");
        std::fs::create_dir_all(elsewhere.parent().expect("parent")).expect("dir");
        std::fs::write(&elsewhere, lost_claude_transcript(&world.lost)).expect("earlier");
        let project = world.own.parent().expect("project").to_path_buf();
        let empty = project.join("empty.jsonl");
        std::fs::write(&empty, "{\"type\":\"summary\"}\n").expect("empty");
        assert_eq!(
            recover(&world, std::slice::from_ref(&elsewhere), None),
            None
        );
        let recovered = recover(
            &world,
            &[
                elsewhere,
                project.join("missing.jsonl"),
                empty,
                world.own.clone(),
            ],
            None,
        )
        .expect("the attributed transcript of the lost directory");
        assert_eq!(recovered.source, world.own);
    }

    /// A seed behind the transcript (the history had the prompt only) is
    /// replaced by the transcript, which holds everything it holds; so is a
    /// seed whose prompt the transcript holds inside its composed first turn.
    #[test]
    #[serial_test::parallel(env)]
    fn a_seed_behind_the_transcript_is_replaced() {
        let world = recovery_world();
        let seed = seed_file(&world.dir, &["Read a.txt, then report."], false);
        assert!(recover(&world, std::slice::from_ref(&world.own), Some(&seed)).is_some());
        let composed = world.dir.join("composed.jsonl");
        std::fs::write(
            &composed,
            lost_claude_transcript(&world.lost).replace(
                "Read a.txt, then report.",
                "Task fragments.\\n\\nRead a.txt, then report.",
            ),
        )
        .expect("composed");
        let project = world.own.parent().expect("project").to_path_buf();
        let composed_own = project.join("composed-own.jsonl");
        std::fs::rename(&composed, &composed_own).expect("move");
        assert!(
            recover(&world, &[composed_own], Some(&seed)).is_some(),
            "the composed first turn holds the recorded prompt"
        );
    }

    /// A seed as complete as the transcript, or holding a turn the transcript
    /// lacks (one delivered while the session was dormant), is kept: no
    /// recorded turn is dropped.
    #[test]
    #[serial_test::parallel(env)]
    fn a_seed_the_transcript_does_not_cover_is_kept() {
        let world = recovery_world();
        let complete = seed_file(&world.dir, &["Read a.txt, then report."], true);
        assert_eq!(
            recover(&world, std::slice::from_ref(&world.own), Some(&complete)),
            None
        );
        let other = seed_file(
            &world.dir,
            &["Read a.txt, then report.", "A dormant turn."],
            false,
        );
        assert_eq!(
            recover(&world, std::slice::from_ref(&world.own), Some(&other)),
            None
        );
    }

    /// A transcript larger than the bound is not read, and nothing is
    /// recovered from it.
    #[test]
    #[serial_test::parallel(env)]
    fn an_oversized_transcript_is_not_read() {
        let world = recovery_world();
        let file = std::fs::File::options().append(true).open(&world.own).expect("open");
        file.set_len(MAX_RECOVERED_TRANSCRIPT_BYTES + 1).expect("grow");
        assert_eq!(
            recover(&world, std::slice::from_ref(&world.own), None),
            None
        );
        let _ = &world.unrelated;
    }

    /// A transcript in `dir` whose first user message, recorded in `cwd`, is
    /// `prompt` after Claude Code's own context block.
    fn transcript_with_prompt(dir: &Path, cwd: &Path, id: &str, prompt: &str) -> PathBuf {
        std::fs::create_dir_all(dir).expect("project");
        let path = dir.join(format!("{id}.jsonl"));
        let cwd = cwd.to_string_lossy();
        let records = [
            json!({"type": "queue-operation", "sessionId": id}),
            json!({"type": "user", "sessionId": id, "cwd": cwd, "message": {"role": "user", "content": [
                {"type": "text", "text": "<system-reminder>context</system-reminder>"},
                {"type": "text", "text": prompt}]}}),
            json!({"type": "assistant", "sessionId": id, "cwd": cwd, "message": {"role": "assistant",
                "content": [{"type": "text", "text": "ok"}]}}),
        ];
        std::fs::write(
            &path,
            records.iter().map(|record| format!("{record}\n")).collect::<String>(),
        )
        .expect("transcript");
        path
    }

    struct WatchWorld {
        _temp: tempfile::TempDir,
        dir: PathBuf,
        cwd: PathBuf,
        claude_dir: PathBuf,
        project: PathBuf,
    }

    fn watch_world() -> WatchWorld {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = dunce::canonicalize(temp.path()).expect("canonical");
        let cwd = dir.join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let claude_dir = dir.join(".claude");
        let project = claude_dir
            .join("projects")
            .join(ah_core::agent_paths::claude_project_dir_name(&cwd));
        WatchWorld {
            _temp: temp,
            dir,
            cwd,
            claude_dir,
            project,
        }
    }

    fn watch(world: &WatchWorld, prompt: &str) -> LaunchTranscriptWatch {
        LaunchTranscriptWatch::before_launch(&world.claude_dir, &world.cwd, Some(prompt))
            .expect("watch")
    }

    /// The watch takes the one new transcript whose first user message is
    /// the launch's, in the launch's directory: the prompt, or the prompt
    /// after text the launcher put in front of it. It leaves out a transcript
    /// that was there before, one with another prompt, and finds nothing
    /// while there is none.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_watch_takes_only_its_own_new_transcript() {
        let world = watch_world();
        let earlier = transcript_with_prompt(&world.project, &world.cwd, "earlier", "Wake up.");
        assert!(
            LaunchTranscriptWatch::before_launch(&world.claude_dir, &world.cwd, None).is_none()
        );
        assert!(
            LaunchTranscriptWatch::before_launch(&world.claude_dir, &world.cwd, Some("  "))
                .is_none()
        );
        let mut watch = watch(&world, "Wake up.");
        assert_eq!(watch.find(), LaunchTranscriptFinding::Pending);
        std::fs::write(&earlier, "touched after the watch\n").expect("touch");
        transcript_with_prompt(&world.project, &world.cwd, "another", "Something else.");
        assert_eq!(
            watch.find(),
            LaunchTranscriptFinding::Pending,
            "neither is the launch's"
        );
        let own = transcript_with_prompt(
            &world.project,
            &world.cwd,
            "own",
            "A notice the launcher prepends.\nWake up.\n",
        );
        assert_eq!(
            watch.find(),
            LaunchTranscriptFinding::Found(own, "own".to_string())
        );
    }

    /// A foreign transcript whose message goes on past the launch's prompt
    /// (a superset of it) is not the launch's, nor is one recorded in
    /// another directory under the same project key; the launch's own beside
    /// them is found.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_watch_refuses_a_superset_prompt_and_another_cwd() {
        let world = watch_world();
        let mut watch = watch(&world, "Wake up.");
        transcript_with_prompt(
            &world.project,
            &world.cwd,
            "superset",
            "Wake up. Then refactor the parser.",
        );
        transcript_with_prompt(
            &world.project,
            &world.dir.join("elsewhere"),
            "elsewhere",
            "Wake up.",
        );
        assert_eq!(watch.find(), LaunchTranscriptFinding::Pending);
        let own = transcript_with_prompt(&world.project, &world.cwd, "own", "Wake up.");
        assert_eq!(
            watch.find(),
            LaunchTranscriptFinding::Found(own, "own".to_string())
        );
    }

    /// A transcript the execution-transcript record already attributes (to
    /// another session, or another execution) is never taken.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_watch_refuses_an_attributed_transcript() {
        let world = watch_world();
        let record = world.dir.join(crate::recorded_native_sessions::EXECUTION_LEDGER_FILE_NAME);
        let mut watch = watch(&world, "Wake up.").refusing_attributed_in(record.clone());
        let theirs = transcript_with_prompt(&world.project, &world.cwd, "theirs", "Wake up.");
        crate::recorded_native_sessions::RecordedNativeSessionsLedger::new(
            world.dir.join(crate::recorded_native_sessions::LEDGER_FILE_NAME),
            "another-session",
        )
        .record_execution(
            &ah_core::observed_events::AgentType::ClaudeCode,
            "theirs",
            &theirs,
        )
        .expect("attribute");
        assert_eq!(
            watch.find(),
            LaunchTranscriptFinding::Pending,
            "attributed already"
        );
        let own = transcript_with_prompt(&world.project, &world.cwd, "own", "Wake up.");
        assert_eq!(
            watch.find(),
            LaunchTranscriptFinding::Found(own, "own".to_string())
        );
    }

    /// A match that appears before the launch's own is attributed at once,
    /// and revoked when the launch's own joins it inside the settle window:
    /// with the real record, recovery then has no transcript for the
    /// session. Two matches at once attribute nothing. A single match that
    /// stays the only one keeps its attribution.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_watch_revokes_an_attribution_a_second_match_contradicts() {
        use crate::recorded_native_sessions::{
            LEDGER_FILE_NAME, RecordedNativeSessionsLedger, execution_transcripts_of,
        };
        use ah_core::observed_events::AgentType;
        let run = |world: &WatchWorld, watch: LaunchTranscriptWatch, settle_ms: u64| {
            let ledger =
                RecordedNativeSessionsLedger::new(world.dir.join(LEDGER_FILE_NAME), "session");
            let revoker = ledger.clone();
            watch
                .spawn(
                    std::time::Duration::from_millis(10),
                    std::time::Duration::from_millis(settle_ms),
                    std::time::Duration::from_secs(5),
                    move |id, path| {
                        ledger.record_execution(&AgentType::ClaudeCode, id, path).unwrap()
                    },
                    move |id, path| {
                        revoker.revoke_execution(&AgentType::ClaudeCode, id, path).unwrap()
                    },
                )
                .expect("spawn")
        };
        let listed = |world: &WatchWorld| {
            execution_transcripts_of(
                &world.dir.join(crate::recorded_native_sessions::EXECUTION_LEDGER_FILE_NAME),
                "session",
                &AgentType::ClaudeCode,
            )
            .expect("read the record")
        };

        // A foreign match first, the launch's own inside the window.
        let first = watch_world();
        let handle = run(
            &first,
            watch(&first, "Wake up.").refusing_attributed_in(
                first.dir.join(crate::recorded_native_sessions::EXECUTION_LEDGER_FILE_NAME),
            ),
            1000,
        );
        let foreign = transcript_with_prompt(&first.project, &first.cwd, "foreign", "Wake up.");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while listed(&first).is_empty() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(listed(&first), vec![foreign], "attributed at once");
        transcript_with_prompt(&first.project, &first.cwd, "own", "Wake up.");
        assert_eq!(
            handle.join().expect("join"),
            LaunchTranscriptFinding::Ambiguous
        );
        assert!(
            listed(&first).is_empty(),
            "revoked: no transcript stands for the session"
        );

        // Two at once.
        let second = watch_world();
        let mut both = watch(&second, "Wake up.");
        transcript_with_prompt(&second.project, &second.cwd, "one", "Wake up.");
        transcript_with_prompt(&second.project, &second.cwd, "two", "Wake up.");
        assert_eq!(both.find(), LaunchTranscriptFinding::Ambiguous);
        assert_eq!(
            run(&second, both, 50).join().expect("join"),
            LaunchTranscriptFinding::Ambiguous
        );
        assert!(listed(&second).is_empty(), "nothing is recorded");

        // One that stays the only one.
        let third = watch_world();
        let handle = run(
            &third,
            watch(&third, "Wake up.").refusing_attributed_in(
                third.dir.join(crate::recorded_native_sessions::EXECUTION_LEDGER_FILE_NAME),
            ),
            100,
        );
        let own = transcript_with_prompt(&third.project, &third.cwd, "own", "Wake up.");
        assert_eq!(
            handle.join().expect("join"),
            LaunchTranscriptFinding::Found(own.clone(), "own".to_string())
        );
        assert_eq!(listed(&third), vec![own]);
    }

    /// A rejected candidate is read again only when it changes, and only its
    /// head is read: a transcript whose first user message is followed by
    /// more than the head bound is judged from its head.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_watch_reads_each_candidate_head_once_per_change() {
        let world = watch_world();
        let mut watch = watch(&world, "Wake up.");
        let other = transcript_with_prompt(&world.project, &world.cwd, "other", "Something else.");
        assert_eq!(watch.find(), LaunchTranscriptFinding::Pending);
        assert_eq!(watch.find(), LaunchTranscriptFinding::Pending);
        assert_eq!(
            watch.heads_read(),
            1,
            "an unchanged rejected candidate is not read again"
        );
        let mut file = std::fs::File::options().append(true).open(&other).expect("open");
        std::io::Write::write_all(&mut file, b"{\"type\":\"summary\"}\n").expect("append");
        drop(file);
        assert_eq!(watch.find(), LaunchTranscriptFinding::Pending);
        assert_eq!(watch.heads_read(), 2, "a changed candidate is judged again");

        let own = transcript_with_prompt(&world.project, &world.cwd, "own", "Wake up.");
        let file = std::fs::File::options().append(true).open(&own).expect("open");
        file.set_len(LAUNCH_TRANSCRIPT_HEAD_BYTES * 4)
            .expect("grow past the head bound");
        assert_eq!(
            watch.find(),
            LaunchTranscriptFinding::Found(own, "own".to_string())
        );
    }

    /// The launcher can be killed a moment after its agent writes the first
    /// user message (a server restart under a live session): the first unique
    /// match is attributed at once, not after the settle window, so the
    /// attribution survives a kill inside the window.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_watch_attributes_the_first_unique_match_at_once() {
        let world = watch_world();
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = recorded.clone();
        let _handle = watch(&world, "Wake up.")
            .spawn(
                std::time::Duration::from_millis(10),
                std::time::Duration::from_secs(60),
                std::time::Duration::from_secs(120),
                move |id, _| sink.lock().unwrap().push(id.to_string()),
                |_, _| panic!("nothing contradicts the match"),
            )
            .expect("spawn");
        transcript_with_prompt(&world.project, &world.cwd, "own", "Wake up.");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while recorded.lock().unwrap().is_empty() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // The thread is still inside its settle window; the process could end
        // here, and the attribution must already be written.
        assert_eq!(*recorded.lock().unwrap(), vec!["own".to_string()]);
    }
}
