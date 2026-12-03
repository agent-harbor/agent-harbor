// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ledger of native sessions Agent Harbor recorded
//! (`$AH_HOME/recorded-native-sessions.jsonl`,
//! `specs/Fleet-Session-Archive.md` §3 "Exclusions").
//!
//! `ah agent record` turns an agent's native session file into conversation
//! events of its own recording, which reaches the central server as a recorded
//! session. When the agent's home lies inside a store that `ah session import
//! --upload` scans (a launch that named `CLAUDE_CONFIG_DIR`, `CODEX_HOME` or a
//! child `HOME` there), the same file is also among the user's own sessions,
//! and the import would upload it a second time. The recording cannot tell the
//! import which native session it came from: the recorder lowers the native
//! session header to no `SessionEvent`. So the recorder writes it down here,
//! once per native session file it pins, and the import skips what is listed.
//! The import still uploads a listed session's sub-agents and forks (their
//! transcripts are files of their own, which the recorder does not follow),
//! naming the Agent Harbor session of the parent's line as their parent
//! ([`RecordedNativeSessions::recording_session`]).
//!
//! Each line is one JSON object ([`RecordedNativeSessionEntry`]): `agent` (the
//! import's agent name, [`ledger_agent_name`]), `native_session_id`, the
//! canonical `native_path`, the Agent Harbor `session_id` and `recorded_at`.
//! A line is written in one `write` of the whole line to a file opened for
//! appending, under an exclusive advisory lock on the file, so concurrent
//! recorders never interleave lines. The file is created owner-only on Unix:
//! it names session files, and their paths name working directories.
//!
//! A transcript the recorder follows for an in-place resume of a native session
//! (§5, "Native session in place") is not listed: only the turns appended
//! during the resume are recorded, and the session's earlier history reaches
//! the server only through the import. A transcript the launcher installed
//! from an archived recording is listed, since all of it is on the server
//! already. The caller decides: [`RecordedNativeSessionsLedger::record`] lists
//! what it is given.
//!
//! A miss (a ledger that cannot be written, a line that cannot be read) costs
//! a duplicate upload, never a loss, so failures here are logged and never
//! stop a recording.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, BufRead as _, Write as _};
use std::path::{Path, PathBuf};

use ah_core::observed_events::AgentType;
use chrono::{DateTime, Utc};
use fs2::FileExt as _;
use serde::{Deserialize, Serialize};

/// The ledger's file name under `$AH_HOME`.
pub const LEDGER_FILE_NAME: &str = "recorded-native-sessions.jsonl";

/// The file name, beside the ledger, of the execution-transcript record: the
/// native transcript each execution of an Agent Harbor session ran, positively
/// attributed to it.
///
/// The ledger above is for the import, so it leaves out a fork's transcript
/// and lists a session only once its recorder follows it. A relaunch of a
/// session whose process was lost needs the lost execution's own transcript,
/// including a fork's, and including one the recorder had not followed yet.
/// So each attribution is written here as well, in the same line format
/// ([`RecordedNativeSessionEntry`]), from two sources:
///
/// - the launcher, when it names the transcript itself: a Claude Code launch
///   that pins its conversation id (`--session-id <uuid>`) writes
///   `<uuid>.jsonl` under its working directory's project key, before the
///   agent starts;
/// - the recorder, whenever its attribution follows a main session
///   (`session_attribution`, rule 3), forks included.
///
/// `crate::resumed_session::recover_lost_claude_session` reads it, and it
/// recovers nothing that is not listed here for the session.
pub const EXECUTION_LEDGER_FILE_NAME: &str = "session-execution-transcripts.jsonl";

/// The file name, beside the execution-transcript record, of its revocations:
/// attributions withdrawn after they were written, in the same line format.
///
/// The launcher attributes a fresh launch's transcript as soon as it is the
/// one match (`crate::resumed_session::LaunchTranscriptWatch`), because the
/// launcher can be killed a moment after its agent starts. If a second match
/// appears within the settle window, the attribution was not proven, and it
/// is revoked here. A revoked transcript is never a candidate again, and a
/// revocation newer than every attribution of the session leaves the session
/// with no attributed transcript ([`execution_transcripts_of`]): the latest
/// execution's transcript is unknown, so nothing is recovered.
pub const EXECUTION_REVOCATIONS_FILE_NAME: &str = "session-execution-revocations.jsonl";

/// One line of the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedNativeSessionEntry {
    /// The import's agent name ([`ledger_agent_name`]).
    pub agent: String,
    /// The native session id the recorder pinned.
    pub native_session_id: String,
    /// The canonical path of the native session file (a shared store's
    /// database for a store session).
    pub native_path: PathBuf,
    /// The Agent Harbor session that recorded it.
    pub session_id: String,
    pub recorded_at: DateTime<Utc>,
}

/// The import's name for `agent` (`ah session import`'s `SessionFileAgent`
/// names), or `None` for an agent the import never reads.
///
/// The import compares these names with its own, so they must stay equal to
/// `ah_cli::session_file_cmd::SessionFileAgent::as_str` (a test there pins
/// it).
pub fn ledger_agent_name(agent: &AgentType) -> Option<&'static str> {
    Some(match agent {
        AgentType::ClaudeCode => "claude-code",
        AgentType::Codex => "codex",
        AgentType::Goose => "goose",
        AgentType::OpenCode => "opencode",
        AgentType::Grok => "grok",
        AgentType::Gemini => "gemini",
        AgentType::Qwen => "qwen",
        AgentType::Copilot => "copilot",
        AgentType::AntiGravity => "antigravity",
        AgentType::Cursor => "cursor",
        AgentType::CopilotChat => "copilot-chat",
        AgentType::Windsurf => "windsurf",
        AgentType::Zed => "zed",
        AgentType::Muse => "muse",
        AgentType::Zcode => "zcode",
        AgentType::MinimaxCode => "minimax-code",
        AgentType::MockAgent | AgentType::Unknown(_) => return None,
    })
}

/// The ledger's path for this process: `$AH_HOME/recorded-native-sessions.jsonl`,
/// where `$AH_HOME` defaults to `~/.agent-harbor` (the managed state root that
/// also holds the agent homes, `$AH_HOME/agents/<agent>/`). `None` when no home
/// directory can be determined.
pub fn default_ledger_path() -> Option<PathBuf> {
    ah_home().map(|home| home.join(LEDGER_FILE_NAME))
}

/// The execution-transcript record's path for this process
/// ([`EXECUTION_LEDGER_FILE_NAME`] under `$AH_HOME`).
pub fn default_execution_ledger_path() -> Option<PathBuf> {
    ah_home().map(|home| home.join(EXECUTION_LEDGER_FILE_NAME))
}

/// The native transcripts of `agent` attributed to the executions of the
/// Agent Harbor session `session_id` in the execution-transcript record at
/// `path` ([`EXECUTION_LEDGER_FILE_NAME`]), the most recently attributed
/// first. A missing record lists nothing.
///
/// # Errors
///
/// When the record exists and cannot be read.
pub fn execution_transcripts_of(
    path: &Path,
    session_id: &str,
    agent: &AgentType,
) -> io::Result<Vec<PathBuf>> {
    let Some(agent) = ledger_agent_name(agent) else {
        return Ok(Vec::new());
    };
    let record = RecordedNativeSessions::load(path)?;
    let revocations =
        RecordedNativeSessions::load(&path.with_file_name(EXECUTION_REVOCATIONS_FILE_NAME))?;
    let revoked: Vec<&RecordedNativeSessionEntry> = revocations
        .by_session
        .get(session_id)
        .map(|entries| entries.iter().filter(|entry| entry.agent == agent).collect())
        .unwrap_or_default();
    let mut entries: Vec<&RecordedNativeSessionEntry> = record
        .by_session
        .get(session_id)
        .map(|entries| entries.iter().filter(|entry| entry.agent == agent).collect())
        .unwrap_or_default();
    // The latest execution's attribution was withdrawn: its transcript is
    // unknown, so no earlier one stands in for it.
    let latest_attribution = entries.iter().map(|entry| entry.recorded_at).max();
    let latest_revocation = revoked.iter().map(|entry| entry.recorded_at).max();
    if latest_revocation.is_some() && latest_revocation >= latest_attribution {
        return Ok(Vec::new());
    }
    entries.retain(|entry| !revoked.iter().any(|revoked| revoked.native_path == entry.native_path));
    // Ledger order is attribution order; a stable sort keeps it among equal
    // timestamps.
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.recorded_at));
    let mut paths = Vec::new();
    for entry in entries {
        if !paths.contains(&entry.native_path) {
            paths.push(entry.native_path.clone());
        }
    }
    Ok(paths)
}

/// `$AH_HOME`, else `~/.agent-harbor` (`ah_core::resolve_effective_user_home`).
pub fn ah_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("AH_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(home));
    }
    ah_core::resolve_effective_user_home().map(|home| home.join(".agent-harbor"))
}

/// Whether the recorder may write the ledger at [`default_ledger_path`]: always,
/// except inside a `cargo nextest` run (the `NEXTEST` variable, which nextest
/// sets for every test process and which the processes a test starts inherit)
/// where neither `AH_HOME` nor `_AH_TEST_HOME` (`ah_core::AH_TEST_HOME_ENV`)
/// names the state root.
///
/// A test safety net, as `ah-mux`'s tmux socket guard is: many tests start
/// `ah agent record` with a native agent, and one that isolates only the
/// agent's store (`CLAUDE_CONFIG_DIR`, say) would otherwise append synthetic
/// lines to the real user's `~/.agent-harbor/recorded-native-sessions.jsonl`.
/// A test of the ledger names its root, as `ah session import --upload`'s
/// suite does. `NEXTEST` is never set outside a test run, so production
/// recordings are unaffected.
pub fn ledger_is_isolated_for_tests() -> bool {
    ledger_isolated(|name| std::env::var_os(name).filter(|value| !value.is_empty()).is_some())
}

/// [`ledger_is_isolated_for_tests`] over `is_set` (whether a variable is set
/// and not empty).
fn ledger_isolated(is_set: impl Fn(&str) -> bool) -> bool {
    !is_set("NEXTEST") || is_set("AH_HOME") || is_set(ah_core::AH_TEST_HOME_ENV)
}

/// The writer one recording uses: the ledger file and the recording's Agent
/// Harbor session id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedNativeSessionsLedger {
    path: PathBuf,
    session_id: String,
}

impl RecordedNativeSessionsLedger {
    pub fn new(path: PathBuf, session_id: impl Into<String>) -> Self {
        Self {
            path,
            session_id: session_id.into(),
        }
    }

    /// The writer for `session_id` at [`default_ledger_path`]: the one every
    /// `ah agent record` uses. `None` without a home directory, and in a test
    /// run whose `$AH_HOME` is not isolated ([`ledger_is_isolated_for_tests`]).
    pub fn for_session(session_id: impl Into<String>) -> Option<Self> {
        if !ledger_is_isolated_for_tests() {
            tracing::warn!(
                "a cargo-nextest run without AH_HOME or _AH_TEST_HOME: the ledger of recorded \
                 native sessions is not written, so that a test never appends to the real \
                 user's ledger"
            );
            return None;
        }
        default_ledger_path().map(|path| Self::new(path, session_id))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append the line for `native_session_id` of `agent` in `native_path`
    /// (canonicalized here; the path as given when that fails). An agent the
    /// import never reads is not listed.
    ///
    /// # Errors
    ///
    /// When the ledger cannot be created, locked or written.
    pub fn record(
        &self,
        agent: &AgentType,
        native_session_id: &str,
        native_path: &Path,
    ) -> io::Result<()> {
        self.append(&self.path, agent, native_session_id, native_path)
    }

    /// The execution-transcript record beside this ledger
    /// ([`EXECUTION_LEDGER_FILE_NAME`]).
    pub fn execution_path(&self) -> PathBuf {
        self.path.with_file_name(EXECUTION_LEDGER_FILE_NAME)
    }

    /// Withdraw this ledger's session's attribution of the transcript
    /// `native_path` (session `native_session_id` of `agent`), in the
    /// revocations beside the execution-transcript record
    /// ([`EXECUTION_REVOCATIONS_FILE_NAME`]).
    ///
    /// # Errors
    ///
    /// When the revocations cannot be created, locked or written.
    pub fn revoke_execution(
        &self,
        agent: &AgentType,
        native_session_id: &str,
        native_path: &Path,
    ) -> io::Result<()> {
        self.append(
            &self.path.with_file_name(EXECUTION_REVOCATIONS_FILE_NAME),
            agent,
            native_session_id,
            native_path,
        )
    }

    /// Attribute the transcript `native_path` (session `native_session_id` of
    /// `agent`) to an execution of this ledger's session, in the
    /// execution-transcript record ([`EXECUTION_LEDGER_FILE_NAME`]).
    ///
    /// # Errors
    ///
    /// When the record cannot be created, locked or written.
    pub fn record_execution(
        &self,
        agent: &AgentType,
        native_session_id: &str,
        native_path: &Path,
    ) -> io::Result<()> {
        self.append(
            &self.execution_path(),
            agent,
            native_session_id,
            native_path,
        )
    }

    fn append(
        &self,
        path: &Path,
        agent: &AgentType,
        native_session_id: &str,
        native_path: &Path,
    ) -> io::Result<()> {
        let Some(agent) = ledger_agent_name(agent) else {
            return Ok(());
        };
        let entry = RecordedNativeSessionEntry {
            agent: agent.to_string(),
            native_session_id: native_session_id.to_string(),
            native_path: std::fs::canonicalize(native_path)
                .unwrap_or_else(|_| native_path.to_path_buf()),
            session_id: self.session_id.clone(),
            recorded_at: Utc::now(),
        };
        let mut line = serde_json::to_vec(&entry).map_err(io::Error::other)?;
        line.push(b'\n');
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.lock_exclusive()?;
        // A writer that died mid-line left a torn last line: end it first, or
        // this line would be glued to it and lost with it.
        if ends_without_newline(path)? {
            line.insert(0, b'\n');
        }
        // One write of the whole line, in append mode: the line lands at the
        // end, after every line another holder of the lock wrote.
        let written = file.write_all(&line).and_then(|()| file.flush());
        let unlocked = fs2::FileExt::unlock(&file);
        written.and(unlocked)
    }
}

/// Whether the file at `path` is non-empty and does not end with a newline.
fn ends_without_newline(path: &Path) -> io::Result<bool> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// What a ledger lists, for the import's lookups.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordedNativeSessions {
    /// `(agent, native_session_id)` to the Agent Harbor session that recorded
    /// it (the last line wins when several list it).
    sessions: HashMap<(String, String), String>,
    paths: HashSet<PathBuf>,
    /// Every listed entry by the Agent Harbor session that recorded it, in
    /// ledger order.
    by_session: HashMap<String, Vec<RecordedNativeSessionEntry>>,
    /// Lines that were not a ledger entry (a torn write, say); they list
    /// nothing.
    pub unreadable_lines: u64,
}

impl RecordedNativeSessions {
    /// Read the ledger at `path`. A missing ledger lists nothing.
    ///
    /// # Errors
    ///
    /// When the ledger exists and cannot be read.
    pub fn load(path: &Path) -> io::Result<Self> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut ledger = Self::default();
        for line in io::BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<RecordedNativeSessionEntry>(&line) {
                Ok(entry) => ledger.insert(entry),
                Err(_) => ledger.unreadable_lines += 1,
            }
        }
        Ok(ledger)
    }

    /// List `entry`.
    pub fn insert(&mut self, entry: RecordedNativeSessionEntry) {
        self.by_session.entry(entry.session_id.clone()).or_default().push(entry.clone());
        self.sessions.insert((entry.agent, entry.native_session_id), entry.session_id);
        // An entry is written with its path canonicalized when it exists then,
        // and as given otherwise (a transcript attributed before it is
        // written). Both spellings are listed, the second resolved now, so
        // a path through a symlinked directory and its target both match.
        if let Ok(canonical) = std::fs::canonicalize(&entry.native_path) {
            self.paths.insert(canonical);
        }
        self.paths.insert(entry.native_path);
    }

    /// The native session the Agent Harbor session `session_id` recorded for
    /// `agent` (an import agent name): the last line that lists one. This is
    /// how a runner learns the native session id of the conversation it
    /// carries across an upgrade (`specs/Live-Upgrades.md` § Stop and resume,
    /// step 1).
    pub fn native_session_of(
        &self,
        session_id: &str,
        agent: &str,
    ) -> Option<&RecordedNativeSessionEntry> {
        self.by_session.get(session_id)?.iter().rev().find(|entry| entry.agent == agent)
    }

    /// Whether the native session `native_session_id` of `agent` (an import
    /// agent name) is listed.
    pub fn lists_session(&self, agent: &str, native_session_id: &str) -> bool {
        self.sessions.contains_key(&(agent.to_string(), native_session_id.to_string()))
    }

    /// The Agent Harbor session that recorded the native session
    /// `native_session_id` of `agent` (an import agent name), when it is
    /// listed: the parent that the import links a listed session's
    /// sub-agents and forks to (`specs/Fleet-Session-Archive.md` §3,
    /// "Exclusions"). Of several lines naming it, the last one read.
    pub fn recording_session(&self, agent: &str, native_session_id: &str) -> Option<&str> {
        self.sessions
            .get(&(agent.to_string(), native_session_id.to_string()))
            .map(String::as_str)
    }

    /// Whether the session file at `path` is listed. Both sides are compared
    /// canonicalized, each falling back to the path as written when it cannot
    /// be: `path` as given and resolved here, the entries as written and as
    /// resolved when the ledger was read.
    pub fn lists_path(&self, path: &Path) -> bool {
        self.paths.contains(path)
            || std::fs::canonicalize(path).is_ok_and(|canonical| self.paths.contains(&canonical))
    }

    /// Whether nothing is listed.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.paths.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A revoked attribution is not a candidate, and a revocation newer than
    /// every attribution of the session leaves it with none; an attribution
    /// written after a revocation stands.
    #[test]
    fn a_revoked_attribution_is_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = RecordedNativeSessionsLedger::new(dir.path().join(LEDGER_FILE_NAME), "s");
        let earlier = dir.path().join("earlier.jsonl");
        let provisional = dir.path().join("provisional.jsonl");
        ledger.record_execution(&AgentType::ClaudeCode, "earlier", &earlier).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        ledger
            .record_execution(&AgentType::ClaudeCode, "provisional", &provisional)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        ledger
            .revoke_execution(&AgentType::ClaudeCode, "provisional", &provisional)
            .unwrap();
        let listed = |ledger: &RecordedNativeSessionsLedger| {
            execution_transcripts_of(&ledger.execution_path(), "s", &AgentType::ClaudeCode).unwrap()
        };
        assert!(
            listed(&ledger).is_empty(),
            "the latest execution's attribution was withdrawn: nothing stands in for it"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        let later = dir.path().join("later.jsonl");
        ledger.record_execution(&AgentType::ClaudeCode, "later", &later).unwrap();
        assert_eq!(
            listed(&ledger),
            vec![later, earlier],
            "the revoked one is left out"
        );
    }

    /// A transcript attributed by a path through a symlinked configuration
    /// directory, before the transcript existed (the launcher attributes a
    /// pinned conversation before the agent writes it), is listed under the
    /// path it resolves to, and under the symlinked one.
    #[cfg(unix)]
    #[test]
    fn a_path_attributed_through_a_symlink_is_listed_by_either_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let real = base.join("real-config");
        std::fs::create_dir_all(real.join("projects/key")).unwrap();
        let link = base.join("linked-config");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let through_link = link.join("projects/key/conversation.jsonl");
        let ledger = RecordedNativeSessionsLedger::new(base.join(LEDGER_FILE_NAME), "ah-session-1");
        ledger
            .record_execution(&AgentType::ClaudeCode, "conversation", &through_link)
            .unwrap();
        // The agent writes the transcript afterwards.
        std::fs::write(real.join("projects/key/conversation.jsonl"), "{}\n").unwrap();

        let listed = RecordedNativeSessions::load(&ledger.execution_path()).unwrap();
        assert!(listed.lists_path(&real.join("projects/key/conversation.jsonl")));
        assert!(listed.lists_path(&through_link));
        assert!(!listed.lists_path(&real.join("projects/key/other.jsonl")));
    }

    /// An execution's transcript is attributed in the record beside the
    /// ledger, not in the ledger, and is read back for its own session only,
    /// the most recent attribution first.
    #[test]
    fn execution_transcripts_are_listed_per_session_most_recent_first() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(LEDGER_FILE_NAME);
        let first = dir.path().join("first.jsonl");
        let second = dir.path().join("second.jsonl");
        let ours = RecordedNativeSessionsLedger::new(ledger_path.clone(), "ah-session-1");
        let theirs = RecordedNativeSessionsLedger::new(ledger_path.clone(), "ah-session-2");
        ours.record_execution(&AgentType::ClaudeCode, "native-a", &first).unwrap();
        theirs
            .record_execution(
                &AgentType::ClaudeCode,
                "native-x",
                &dir.path().join("x.jsonl"),
            )
            .unwrap();
        ours.record_execution(&AgentType::Codex, "native-c", &dir.path().join("c.jsonl"))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        ours.record_execution(&AgentType::ClaudeCode, "native-b", &second).unwrap();

        assert_eq!(
            ours.execution_path(),
            dir.path().join(EXECUTION_LEDGER_FILE_NAME)
        );
        assert!(!ledger_path.exists(), "the import's ledger is not written");
        let listed = execution_transcripts_of(
            &ours.execution_path(),
            "ah-session-1",
            &AgentType::ClaudeCode,
        )
        .unwrap();
        assert_eq!(listed, vec![second, first]);
        assert!(
            execution_transcripts_of(
                &ours.execution_path(),
                "ah-session-3",
                &AgentType::ClaudeCode
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            execution_transcripts_of(
                &dir.path().join("missing.jsonl"),
                "ah-session-1",
                &AgentType::ClaudeCode
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn lines_round_trip_and_unreadable_lines_list_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let ledger_path = dir.path().join("ah").join(LEDGER_FILE_NAME);
        let ledger = RecordedNativeSessionsLedger::new(ledger_path.clone(), "ah-session-1");
        ledger.record(&AgentType::ClaudeCode, "native-1", &transcript).unwrap();
        ledger.record(&AgentType::MockAgent, "ignored", &transcript).unwrap();
        // A torn line from an interrupted writer.
        let mut file = OpenOptions::new().append(true).open(&ledger_path).unwrap();
        file.write_all(b"{\"agent\":\"codex\",\"native_sess").unwrap();
        drop(file);

        let listed = RecordedNativeSessions::load(&ledger_path).unwrap();
        assert!(listed.lists_session("claude-code", "native-1"));
        assert_eq!(
            listed.recording_session("claude-code", "native-1"),
            Some("ah-session-1")
        );
        assert_eq!(listed.recording_session("codex", "native-1"), None);
        assert!(!listed.lists_session("codex", "native-1"));
        assert!(listed.lists_path(&transcript));
        assert!(!listed.lists_path(&dir.path().join("other.jsonl")));
        assert_eq!(listed.unreadable_lines, 1);

        // The next line is not glued to the torn one.
        ledger.record(&AgentType::Codex, "native-2", &transcript).unwrap();
        let listed = RecordedNativeSessions::load(&ledger_path).unwrap();
        assert!(listed.lists_session("codex", "native-2"));
        assert_eq!(listed.unreadable_lines, 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&ledger_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the ledger is owner-only");
        }
    }

    #[test]
    fn a_test_run_writes_the_ledger_only_under_an_isolated_root() {
        let env = |set: &'static [&'static str]| move |name: &str| set.contains(&name);
        // Production: no test runner.
        assert!(ledger_isolated(env(&[])));
        assert!(ledger_isolated(env(&["AH_HOME"])));
        // A nextest run must name the root.
        assert!(!ledger_isolated(env(&["NEXTEST"])));
        assert!(ledger_isolated(env(&["NEXTEST", "AH_HOME"])));
        assert!(ledger_isolated(env(&[
            "NEXTEST",
            ah_core::AH_TEST_HOME_ENV
        ])));
    }

    /// A runner finds the native session its own session recorded, by the
    /// session id and the agent, the last line winning; another session's
    /// line, another agent's, and a session with none list nothing.
    #[test]
    fn a_session_finds_the_native_session_it_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.jsonl");
        let second = dir.path().join("second.jsonl");
        std::fs::write(&first, "{}\n").unwrap();
        std::fs::write(&second, "{}\n").unwrap();
        let path = dir.path().join(LEDGER_FILE_NAME);
        RecordedNativeSessionsLedger::new(path.clone(), "ah-1")
            .record(&AgentType::ClaudeCode, "native-a", &first)
            .unwrap();
        RecordedNativeSessionsLedger::new(path.clone(), "ah-1")
            .record(&AgentType::ClaudeCode, "native-b", &second)
            .unwrap();
        RecordedNativeSessionsLedger::new(path.clone(), "ah-2")
            .record(&AgentType::ClaudeCode, "native-c", &first)
            .unwrap();
        let listed = RecordedNativeSessions::load(&path).unwrap();
        let found = listed.native_session_of("ah-1", "claude-code").unwrap();
        assert_eq!(found.native_session_id, "native-b");
        assert_eq!(found.native_path, std::fs::canonicalize(&second).unwrap());
        assert!(listed.native_session_of("ah-1", "codex").is_none());
        assert!(listed.native_session_of("ah-3", "claude-code").is_none());
    }

    #[test]
    fn a_missing_ledger_lists_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let listed = RecordedNativeSessions::load(&dir.path().join(LEDGER_FILE_NAME)).unwrap();
        assert!(listed.is_empty());
    }

    #[test]
    fn concurrent_writers_never_interleave_lines() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let ledger_path = dir.path().join(LEDGER_FILE_NAME);
        let threads: Vec<_> = (0..8)
            .map(|writer| {
                let ledger = RecordedNativeSessionsLedger::new(
                    ledger_path.clone(),
                    format!("ah-session-{writer}"),
                );
                let transcript = transcript.clone();
                std::thread::spawn(move || {
                    for line in 0..50 {
                        ledger
                            .record(&AgentType::Codex, &format!("{writer}-{line}"), &transcript)
                            .unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let listed = RecordedNativeSessions::load(&ledger_path).unwrap();
        assert_eq!(listed.unreadable_lines, 0);
        for writer in 0..8 {
            for line in 0..50 {
                assert!(listed.lists_session("codex", &format!("{writer}-{line}")));
            }
        }
    }
}
