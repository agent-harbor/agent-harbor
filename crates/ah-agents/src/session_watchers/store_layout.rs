// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the native stores hold besides the session files the watchers read.
//!
//! The session discovery of `specs/Federated-Session-Search.md` §4 finds
//! session files by their name and place in a store. Two kinds of store
//! entry need more than that (FSA1 classes 9 and 11 in
//! `milestones/2026-10-21-Fleet-Session-Archive.milestones.org`):
//!
//! - Files that look like sessions, or sit among them, but are none
//!   ([`NonSessionStoreFile`]): Claude Code's workflow journal is a `.jsonl`
//!   in the projects store, where every other `.jsonl` is a transcript.
//!   Discovery leaves them out, and a whole-store reader such as the import
//!   dry run counts them under their reason, so a reader of its report knows
//!   the files were seen and why they were not read.
//! - Grok session directories without a transcript
//!   ([`grok_sessions_without_transcript`]): Grok writes a session
//!   directory's `summary.json` when the session starts and its
//!   `chat_history.jsonl` with the first message, so a session that never
//!   got a message has only the summary. Its message counts say whether
//!   that is an empty session or a transcript gone missing.
//!
//! The layouts are documented in `docs/research/Claude-Session-File-Format.md`
//! ("Files that are not transcripts"), `docs/research/Grok-Session-File-Format.md`
//! ("Sessions without a transcript", "`session_search.sqlite`") and
//! `specs/3rd-Party-Agents/Gemini-CLI.md` ("Session store layout"; the
//! project marker, the prompt log and saved chats).

use std::io;
use std::path::{Path, PathBuf};

use ah_core::observed_events::AgentType;
use serde::Deserialize;

/// A Grok session directory's metadata file.
pub const GROK_SUMMARY_FILE: &str = "summary.json";
/// A Grok session directory's transcript, the file the reader converts.
pub const GROK_TRANSCRIPT_FILE: &str = "chat_history.jsonl";

/// A file in a native store that is no session of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NonSessionStoreFile {
    /// Claude Code's workflow tool journal,
    /// `<project>/<session>/subagents/workflows/<workflow>/journal.jsonl`
    /// (Claude Code 2.1.280 on the fleet). Its records are `launched`
    /// (`type` only), and per sub-agent `started` (`agentId`, `key`,
    /// `label`, `phase`) and `result` (`agentId`, `key`, `result`). The
    /// sub-agents' conversations are the `agent-<id>.jsonl` transcripts
    /// beside it, which are sessions; the journal holds no conversation.
    ClaudeWorkflowJournal,
    /// Grok's own full-text search index, `sessions/session_search.sqlite`
    /// (and its `-wal`, `-shm` and `-journal` companions): a `session_docs`
    /// table of one title and one content column per session, under an
    /// FTS5 index. It is derived from the transcripts and holds none.
    GrokSearchIndex,
    /// Gemini CLI's project marker, `tmp/<project>/.project_root`, holding
    /// the project's path. Gemini CLI writes it for every project directory
    /// it creates, whether or not a chat is ever saved under `chats/`.
    GeminiProjectRoot,
    /// Gemini CLI's prompt log, `tmp/<project>/logs.json`: an array of
    /// `{sessionId, messageId, type, message, timestamp}` entries, one per
    /// prompt the user sent, across the project's sessions, for the prompt
    /// history of the input box (`Logger` in
    /// `packages/core/src/core/logger.ts`). Every prompt is also a `user`
    /// message of its session file, which is the conversation.
    GeminiPromptLog,
    /// A Gemini CLI saved chat, `tmp/<project>/checkpoint-<tag>.json`, which
    /// `/chat save <tag>` writes: a copy of the model history (`Content[]`)
    /// of a conversation whose session file holds it, kept to be restored by
    /// `/chat resume <tag>`, with no session identity of its own (`Logger`).
    GeminiChatCheckpoint,
    /// A VS Code Copilot Chat editing session's state,
    /// `workspaceStorage/<window>/chatEditingSessions/<session>/state.json`
    /// and its snapshots `…/contents/<hash>`: the files a chat session
    /// edited, their snapshots and undo stops (`ChatEditingSession`). The
    /// conversation is the chat session's own file
    /// (`crate::copilot_chat_session::paths`).
    CopilotChatEditingState,
    /// A Windsurf channel's implicit trajectory, `implicit/<id>.pb`: the
    /// steps of its Cascade conversations merged into the context the
    /// language server keeps, most of them cleared. The conversations are
    /// the `cascade/<id>.pb` files (`crate::windsurf_session`).
    WindsurfImplicitTrajectory,
}

impl NonSessionStoreFile {
    /// The agent whose store holds this file.
    pub fn agent(self) -> AgentType {
        match self {
            Self::ClaudeWorkflowJournal => AgentType::ClaudeCode,
            Self::GrokSearchIndex => AgentType::Grok,
            Self::GeminiProjectRoot | Self::GeminiPromptLog | Self::GeminiChatCheckpoint => {
                AgentType::Gemini
            }
            Self::CopilotChatEditingState => AgentType::CopilotChat,
            Self::WindsurfImplicitTrajectory => AgentType::Windsurf,
        }
    }

    /// A short, fixed name for what the file is, for reports.
    pub fn reason(self) -> &'static str {
        match self {
            Self::ClaudeWorkflowJournal => "workflow-journal",
            Self::GrokSearchIndex => "search-index",
            Self::GeminiProjectRoot => "project-root-marker",
            Self::GeminiPromptLog => "prompt-log",
            Self::GeminiChatCheckpoint => "chat-checkpoint",
            Self::CopilotChatEditingState => "chat-editing-state",
            Self::WindsurfImplicitTrajectory => "implicit-trajectory",
        }
    }
}

/// The name of `path`'s ancestor `levels` above it (1 is its directory).
fn ancestor_name(path: &Path, levels: usize) -> Option<&str> {
    path.ancestors().nth(levels)?.file_name()?.to_str()
}

/// Whether `path` is, by its name and place, a store file that is no
/// session ([`NonSessionStoreFile`]). Only the path is examined; the file
/// is never opened.
pub fn non_session_store_file(path: &Path) -> Option<NonSessionStoreFile> {
    let name = path.file_name()?.to_str()?;
    if crate::copilot_chat_session::paths::is_editing_state_path(path) {
        return Some(NonSessionStoreFile::CopilotChatEditingState);
    }
    if crate::windsurf_session::is_implicit_trajectory_path(path) {
        return Some(NonSessionStoreFile::WindsurfImplicitTrajectory);
    }
    match name {
        // `workflows/<workflow>/journal.jsonl`; the workflow directory's name
        // (`wf_<id>` on the fleet) is not relied on.
        "journal.jsonl" if ancestor_name(path, 2) == Some("workflows") => {
            Some(NonSessionStoreFile::ClaudeWorkflowJournal)
        }
        ".project_root" if ancestor_name(path, 2) == Some("tmp") => {
            Some(NonSessionStoreFile::GeminiProjectRoot)
        }
        "logs.json" if ancestor_name(path, 2) == Some("tmp") => {
            Some(NonSessionStoreFile::GeminiPromptLog)
        }
        _ if ancestor_name(path, 2) == Some("tmp")
            && name.starts_with("checkpoint-")
            && name.ends_with(".json") =>
        {
            Some(NonSessionStoreFile::GeminiChatCheckpoint)
        }
        _ if ancestor_name(path, 1) == Some("sessions")
            && matches!(
                name.strip_prefix("session_search.sqlite"),
                Some("" | "-wal" | "-shm" | "-journal")
            ) =>
        {
            Some(NonSessionStoreFile::GrokSearchIndex)
        }
        _ => None,
    }
}

/// What a Grok `summary.json` says about its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokSessionSummary {
    /// `info.id`, the session ID.
    pub id: Option<String>,
    /// `info.cwd`, the session's working directory.
    pub cwd: Option<String>,
    /// `num_messages`: every message of the session.
    pub num_messages: u64,
    /// `num_chat_messages`: the messages sent to the model.
    pub num_chat_messages: u64,
}

impl GrokSessionSummary {
    /// Whether the session holds any message, so that it must have a
    /// transcript.
    pub fn holds_messages(&self) -> bool {
        self.num_messages > 0 || self.num_chat_messages > 0
    }
}

#[derive(Deserialize)]
struct RawGrokSummary {
    #[serde(default)]
    info: RawGrokSummaryInfo,
    num_messages: u64,
    num_chat_messages: u64,
}

#[derive(Deserialize, Default)]
struct RawGrokSummaryInfo {
    id: Option<String>,
    cwd: Option<String>,
}

/// Read a Grok `summary.json`. Both message counts are required: without
/// them nothing says whether the session holds messages, and the summary is
/// [`io::ErrorKind::InvalidData`], as is one that is no JSON.
pub fn read_grok_session_summary(path: &Path) -> io::Result<GrokSessionSummary> {
    let bytes = std::fs::read(path)?;
    let raw: RawGrokSummary = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(GrokSessionSummary {
        id: raw.info.id,
        cwd: raw.info.cwd,
        num_messages: raw.num_messages,
        num_chat_messages: raw.num_chat_messages,
    })
}

/// A Grok session directory with a `summary.json` and no transcript.
#[derive(Debug)]
pub struct GrokTranscriptlessSession {
    /// The session directory, `<sessions>/<encoded-cwd>/<session-id>`.
    pub dir: PathBuf,
    /// Its `summary.json`.
    pub summary_path: PathBuf,
    /// The summary, or why it could not be read.
    pub summary: io::Result<GrokSessionSummary>,
}

/// The Grok session directories under `sessions_root`
/// (`<sessions_root>/<encoded-cwd>/<session-id>/`) that hold a
/// `summary.json` and no `chat_history.jsonl`, sorted by path. Symlinks are
/// not followed. A session directory with a transcript is the transcript
/// reader's (session discovery finds its `chat_history.jsonl`). A directory
/// that cannot be listed is an error; a missing `sessions_root` is none.
pub fn grok_sessions_without_transcript(
    sessions_root: &Path,
) -> io::Result<Vec<GrokTranscriptlessSession>> {
    let mut found = Vec::new();
    let cwd_dirs = match std::fs::read_dir(sessions_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error),
    };
    for cwd_dir in cwd_dirs {
        let cwd_dir = cwd_dir?;
        if !cwd_dir.file_type()?.is_dir() {
            continue;
        }
        for session_dir in std::fs::read_dir(cwd_dir.path())? {
            let session_dir = session_dir?;
            if !session_dir.file_type()?.is_dir() {
                continue;
            }
            let dir = session_dir.path();
            let summary_path = dir.join(GROK_SUMMARY_FILE);
            // `symlink_metadata`: a link is no summary of this directory's.
            let is_file = |path: &Path| {
                std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
            };
            if !is_file(&summary_path) || is_file(&dir.join(GROK_TRANSCRIPT_FILE)) {
                continue;
            }
            let summary = read_grok_session_summary(&summary_path);
            found.push(GrokTranscriptlessSession {
                dir,
                summary_path,
                summary,
            });
        }
    }
    found.sort_by(|a, b| a.dir.cmp(&b.dir));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn non_session_files_are_recognized_by_name_and_place() {
        let cases = [
            (
                "/h/.claude/projects/-w/0b0e2f8e/subagents/workflows/wf_1/journal.jsonl",
                Some(NonSessionStoreFile::ClaudeWorkflowJournal),
            ),
            // The workflow's sub-agent transcript is a session.
            (
                "/h/.claude/projects/-w/0b0e2f8e/subagents/workflows/wf_1/agent-a1.jsonl",
                None,
            ),
            // A journal anywhere else is not the workflow tool's.
            ("/h/.claude/projects/-w/journal.jsonl", None),
            (
                "/h/.grok/sessions/session_search.sqlite",
                Some(NonSessionStoreFile::GrokSearchIndex),
            ),
            (
                "/h/.grok/sessions/session_search.sqlite-wal",
                Some(NonSessionStoreFile::GrokSearchIndex),
            ),
            ("/h/.grok/sessions/session_search.sqlite.bak", None),
            ("/h/.grok/sessions/%2Fw/session_search.sqlite", None),
            (
                "/h/.gemini/tmp/0b0e2f8e/.project_root",
                Some(NonSessionStoreFile::GeminiProjectRoot),
            ),
            ("/h/.gemini/tmp/0b0e2f8e/chats/.project_root", None),
            (
                "/h/.gemini/tmp/0b0e2f8e/logs.json",
                Some(NonSessionStoreFile::GeminiPromptLog),
            ),
            ("/h/.gemini/tmp/0b0e2f8e/chats/logs.json", None),
            (
                "/h/.gemini/tmp/0b0e2f8e/checkpoint-review.json",
                Some(NonSessionStoreFile::GeminiChatCheckpoint),
            ),
            ("/h/.gemini/tmp/0b0e2f8e/chats/checkpoint-review.json", None),
            // Deeper below a workflow is not the journal's place.
            (
                "/h/.claude/projects/-w/0b0e2f8e/subagents/workflows/wf_1/x/journal.jsonl",
                None,
            ),
            // Names are matched exactly.
            (
                "/h/.claude/projects/-w/0b0e2f8e/subagents/workflows/wf_1/Journal.jsonl",
                None,
            ),
        ];
        for (path, expected) in cases {
            assert_eq!(non_session_store_file(Path::new(path)), expected, "{path}");
        }
        assert_eq!(
            NonSessionStoreFile::ClaudeWorkflowJournal.agent(),
            AgentType::ClaudeCode
        );
        assert_eq!(
            NonSessionStoreFile::GrokSearchIndex.agent(),
            AgentType::Grok
        );
        assert_eq!(
            NonSessionStoreFile::GeminiProjectRoot.agent(),
            AgentType::Gemini
        );
    }

    /// Windows paths separate their components with `\`, which `Path`
    /// splits there as it splits `/` elsewhere.
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn non_session_files_are_recognized_in_windows_paths() {
        let cases = [
            (
                r"C:\Users\u\.claude\projects\C--w\0b0e2f8e\subagents\workflows\wf_1\journal.jsonl",
                Some(NonSessionStoreFile::ClaudeWorkflowJournal),
            ),
            (
                r"C:\Users\u\.claude\projects\C--w\0b0e2f8e\subagents\workflows\wf_1\agent-a1.jsonl",
                None,
            ),
            (
                r"C:\Users\u\.grok\sessions\session_search.sqlite",
                Some(NonSessionStoreFile::GrokSearchIndex),
            ),
            (
                r"C:\Users\u\.gemini\tmp\0b0e2f8e\.project_root",
                Some(NonSessionStoreFile::GeminiProjectRoot),
            ),
        ];
        for (path, expected) in cases {
            assert_eq!(non_session_store_file(Path::new(path)), expected, "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn grok_summary_needs_both_message_counts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("summary.json");
        write(
            &path,
            r#"{"info":{"id":"s1","cwd":"/w"},"num_messages":0,"num_chat_messages":3,"extra":1}"#,
        );
        let summary = read_grok_session_summary(&path).expect("summary");
        assert_eq!(
            summary,
            GrokSessionSummary {
                id: Some("s1".to_string()),
                cwd: Some("/w".to_string()),
                num_messages: 0,
                num_chat_messages: 3,
            }
        );
        assert!(summary.holds_messages());
        write(&path, r#"{"info":{"id":"s1"},"num_messages":0}"#);
        assert_eq!(
            read_grok_session_summary(&path).map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData)
        );
        write(&path, "{");
        assert_eq!(
            read_grok_session_summary(&path).map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn grok_sessions_without_transcript_lists_summary_only_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("sessions");
        let summary = r#"{"info":{"id":"s","cwd":"/w"},"num_messages":0,"num_chat_messages":0}"#;
        write(&root.join("%2Fw/a/summary.json"), summary);
        write(&root.join("%2Fw/b/summary.json"), summary);
        write(&root.join("%2Fw/b/chat_history.jsonl"), "{}\n");
        std::fs::create_dir_all(root.join("%2Fw/c")).expect("empty session dir");
        write(&root.join("%2Fw/prompt_history.jsonl"), "{}\n");
        write(&root.join("session_search.sqlite"), "");
        let found = grok_sessions_without_transcript(&root).expect("list");
        let dirs: Vec<_> = found.iter().map(|session| session.dir.clone()).collect();
        assert_eq!(dirs, vec![root.join("%2Fw/a")]);
        assert_eq!(found[0].summary_path, root.join("%2Fw/a/summary.json"));
        assert!(!found[0].summary.as_ref().expect("summary").holds_messages());
        assert!(
            grok_sessions_without_transcript(&dir.path().join("missing"))
                .expect("a missing root is no error")
                .is_empty()
        );
    }
}
