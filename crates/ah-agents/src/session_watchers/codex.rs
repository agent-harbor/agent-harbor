// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex Session File Watcher
//!
//! This module provides [`CodexSessionWatcher`] for monitoring Codex CLI
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! Codex session files are stored at:
//! ```text
//! ~/.codex/sessions/YYYY/MM/DD/rollout-<timestamp>-<session-id>.jsonl
//! ```
//!
//! The directory structure organizes sessions by date.
//!
//! # Entry Format
//!
//! Each line in the JSONL file contains a [`CodexRolloutLine`] with a timestamp
//! and an item (session_meta, message, local_shell_call, function_call, or event_msg).
//!
//! Rollouts written before Codex 0.32 (May to September 2025) have no
//! envelope: an untyped `SessionMeta` header line, bare `ResponseItem` lines
//! and `record_type: "state"` snapshots. They are read too; see
//! `docs/research/Codex-Session-File-Format.md` § "Legacy rollouts".
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::CodexSessionWatcher;
//! use std::path::PathBuf;
//!
//! let path = PathBuf::from("/home/user/.codex/sessions/2025/01/15/rollout-2025-01-15T12-00-00-session.jsonl");
//! let mut watcher = CodexSessionWatcher::new(path);
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherError,
    SessionWatcherResult, TailWake, WatchStart, reopen_session_file_if_size_changed,
};

// Re-export Codex session entry types for parsing
use crate::codex_session::{
    CodexContentBlock, CodexMessagePayload, CodexRolloutItem, CodexRolloutLine,
};
use serde::Deserialize as _;

/// The description of the `Unknown` event a `<turn_aborted>` user-message
/// fragment becomes; [`CodexSessionWatcher::carried_reason`] recognises it
/// by this.
const TURN_ABORTED_DESCRIPTION: &str = "Codex turn_aborted";

/// How many bytes the watcher reads from a live rollout at a time. A record
/// larger than this (Codex writes multi-megabyte `item_completed` command
/// outputs) reaches the parser over many reads, which is why its framing must
/// cost no more than the bytes it is given (see
/// `IncrementalJsonlParser::parse_new_content`).
const READ_CHUNK_BYTES: usize = 8192;

/// How many bytes the watcher reads at a time from a rollout declared
/// complete ([`SessionFileWatcher::prepare_complete_read`]). Every read is a
/// seek and a read on tokio's blocking pool; at 8 KiB a 467 MB rollout took
/// some 57,000 of each. Reading a synthetic rollout of that shape 1 MiB at a
/// time cut the import audit's time for it by about 15% and its system time
/// by half. A finished file has no writer to keep up with, so it is read in
/// larger pieces; a live tail keeps [`READ_CHUNK_BYTES`], so that a short
/// append still reaches the parser in one small read.
const COMPLETE_READ_CHUNK_BYTES: usize = 1 << 20;

/// Why a Codex rollout record deliberately projects to no event.
///
/// Every variant is a decision recorded in
/// `docs/research/Codex-Session-File-Format.md` § "Records that convert to no
/// event". [`CodexSessionWatcher::no_event_reason`] names it for one record,
/// so that the import audit can tell a record skipped by design from a lost
/// one. A record of a type the reader does not know is not here: it is
/// handed on as an `Unknown` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodexNoEventReason {
    /// `turn_context`, `compacted`, `world_state`, `token_usage_record`:
    /// model and runtime state, not a conversation turn.
    RuntimeState,
    /// `inter_agent_communication_metadata`: whether the inter-agent message
    /// in the next `response_item` started a turn for its recipient.
    InterAgentMetadata,
    /// `event_msg/user_message`: the UI copy of the prompt that the
    /// preceding `response_item` user message carries and converts.
    UserMessageEvent,
    /// Any other `event_msg` but `task_complete` and the
    /// `CodexSessionWatcher::CARRIED_EVENT_MSG_TYPES`: UI events that mirror
    /// response items (`agent_message` the assistant `message`,
    /// `patch_apply_end` the `apply_patch` call's output, `item_completed`
    /// the item it completes, ...), and turn, thread and token bookkeeping.
    /// `docs/research/Codex-Session-File-Format.md` § "Event messages" lists
    /// each type and what mirrors it.
    UiEvent,
    /// A user message whose only fragments are Codex's
    /// `<environment_context>` (`InjectedFragment::EnvironmentContext`).
    EnvironmentContext,
    /// A user message of other context Codex injects and that projects to
    /// nothing: user instructions (`AGENTS.md`), a skill, or a mix with the
    /// environment context (`InjectedFragment`).
    InjectedContext,
    /// A message, or a user-message event, with no text (an image-only
    /// prompt, or an empty one).
    EmptyContent,
    /// A `developer` or `system` message: the model's instructions.
    Instructions,
    /// A message of a role other than user, assistant, developer or system.
    OtherRole,
    /// Reasoning without readable text (only `encrypted_content`).
    UnreadableReasoning,
    /// A pre-0.32 `{"record_type": "state"}` snapshot.
    StateSnapshot,
    /// A `ghost_snapshot` response item: the harness's undo checkpoint (a
    /// git commit of the worktree), not a conversation turn.
    GhostSnapshot,
    /// A `session_meta` without a session id, or a `response_item` without
    /// a payload.
    Incomplete,
}

impl CodexNoEventReason {
    /// A stable kebab-case name, for reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RuntimeState => "runtime-state",
            Self::InterAgentMetadata => "inter-agent-metadata",
            Self::UserMessageEvent => "user-message-event",
            Self::UiEvent => "ui-event",
            Self::EnvironmentContext => "environment-context",
            Self::InjectedContext => "injected-context",
            Self::EmptyContent => "empty-content",
            Self::Instructions => "instructions",
            Self::OtherRole => "other-role",
            Self::UnreadableReasoning => "unreadable-reasoning",
            Self::StateSnapshot => "state-snapshot",
            Self::GhostSnapshot => "ghost-snapshot",
            Self::Incomplete => "incomplete",
        }
    }
}

/// Incrementally frame and project Codex rollout JSONL bytes.
///
/// This is the shared production parser for both a live
/// [`CodexSessionWatcher`] and consumers that inspect a completed rollout. It
/// deliberately returns one result per complete, non-empty JSONL record so a
/// caller can report a malformed record and continue with later records, as the
/// live watcher does. A single record can project to multiple events (for
/// example, a terminal legacy `local_shell_call` becomes `ToolUse` followed by
/// `ToolResult`) or no events when the record contains execution metadata.
///
/// # A header that names no working directory is held back
///
/// A rollout written before Codex 0.32 has no cwd in its header line: Codex
/// recorded it only in the `<environment_context>` user message it injected
/// as the second or third item (`docs/research/Codex-Session-File-Format.md`
/// § "Legacy rollouts"). So the parser keeps per-session state: a
/// `SessionHeader` whose `cwd` is empty is held back, an environment context
/// that arrives while it is held fills its `cwd`, and the header is released
/// with that record's result. It is also released, still without a cwd, in
/// front of the first record that projects conversation, so it always precedes
/// every conversation event and a session that recorded no environment
/// context is not delayed further. A current rollout's `session_meta` always
/// names its cwd and is never held; the same rule would apply to one that did
/// not. A header held at the end of the input is released by
/// [`Self::finish`] or [`Self::release_held_header`].
#[derive(Debug)]
pub struct CodexSessionEventParser {
    jsonl: IncrementalJsonlParser,
    /// A `SessionHeader` with no cwd, waiting for the environment context.
    held_header: Option<SessionFileEvent>,
}

impl CodexSessionEventParser {
    /// Create a parser whose next byte is at `start_offset` in the rollout.
    pub fn new(start_offset: u64) -> Self {
        Self {
            jsonl: IncrementalJsonlParser::new(start_offset),
            held_header: None,
        }
    }

    /// Count each record line the framing skips for its length as a failed
    /// entry of `watcher` in `failures`
    /// ([`IncrementalJsonlParser::counting_skipped_lines_in`]).
    #[must_use]
    pub fn counting_skipped_lines_in(
        mut self,
        failures: Arc<EntryParseFailures>,
        watcher: &'static str,
    ) -> Self {
        self.jsonl = self.jsonl.counting_skipped_lines_in(failures, watcher);
        self
    }

    /// Project every complete JSONL record in `content`.
    ///
    /// Bytes after the final newline remain buffered. Call [`Self::finish`] only
    /// when the source is known to be complete; a live watcher must retain the
    /// partial record until the agent appends its terminator.
    pub fn parse_new_content(
        &mut self,
        content: &[u8],
    ) -> Vec<SessionWatcherResult<Vec<SessionFileEvent>>> {
        self.jsonl
            .parse_new_content(content)
            .into_iter()
            .map(|(line_offset, json_line)| {
                let projected = CodexSessionWatcher::project_record(line_offset, &json_line);
                self.sequence(projected)
            })
            .collect()
    }

    /// Apply the held-header rule (see the type's docs) to one record's
    /// projection. A record that fails to parse leaves a held header held.
    fn sequence(
        &mut self,
        projected: SessionWatcherResult<ProjectedRecord>,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let ProjectedRecord {
            mut events,
            environment_cwd,
            ..
        } = projected?;
        // Numbered before the held-header rule moves a header: a header keeps
        // its place in its own record, whichever record releases it.
        super::number_record_parts(&mut events);

        let mut cwd_filled = false;
        if let (Some(cwd), Some(header)) = (environment_cwd, self.held_header.as_mut()) {
            if let SessionEntryType::SessionHeader {
                cwd: header_cwd, ..
            } = &mut header.entry_type
            {
                *header_cwd = cwd;
                cwd_filled = true;
            }
        }

        if self.held_header.is_none() {
            if let Some(index) = events.iter().position(|event| {
                matches!(&event.entry_type,
                    SessionEntryType::SessionHeader { cwd, .. } if cwd.trim().is_empty())
            }) {
                self.held_header = Some(events.remove(index));
            }
        }

        if cwd_filled || !events.is_empty() {
            if let Some(header) = self.held_header.take() {
                events.insert(0, header);
            }
        }
        Ok(events)
    }

    /// Project the final buffered record of a completed rollout, if any, and
    /// release a header still held at the end of the input.
    ///
    /// JSON Lines permits the last value to omit a line terminator. Feeding a
    /// synthetic delimiter through the same incremental framer preserves the
    /// live parser's trimming and UTF-8 behavior. The parser's public offset is
    /// restored to the physical file length, so the synthetic byte can never
    /// leak into offsets reported to callers. When the final record fails to
    /// parse, its error is returned and a held header stays available from
    /// [`Self::release_held_header`].
    pub fn finish(&mut self) -> Option<SessionWatcherResult<Vec<SessionFileEvent>>> {
        if !self.jsonl.has_partial_line() {
            return self.release_held_header().map(|header| Ok(vec![header]));
        }

        let physical_end = self.jsonl.offset();
        let mut projected = self.parse_new_content(b"\n");
        self.jsonl.reset(physical_end);
        debug_assert!(projected.len() <= 1);
        projected.pop().map(|result| {
            result.map(|mut events| {
                events.extend(self.release_held_header());
                events
            })
        })
    }

    /// Release the header held for its environment context, if any.
    ///
    /// The live watcher calls this when it has read to the end of the file
    /// and when it stops, so a rollout that never records an environment
    /// context still yields its header.
    pub fn release_held_header(&mut self) -> Option<SessionFileEvent> {
        self.held_header.take()
    }

    /// Return the physical byte offset consumed from the rollout.
    pub fn offset(&self) -> u64 {
        self.jsonl.offset()
    }

    /// Return whether an unterminated record is buffered.
    pub fn has_partial_record(&self) -> bool {
        self.jsonl.has_partial_line()
    }

    /// Clear buffered data and resume at a new physical file offset.
    ///
    /// A held header is discarded with the buffered bytes: it belonged to the
    /// content before the reset, which is read again (a truncated file) or
    /// replaced. The watcher releases it whenever it reaches the end of the
    /// file, so a reopen of a replaced file never discards one.
    pub fn reset(&mut self, new_offset: u64) {
        self.jsonl.reset(new_offset);
        self.held_header = None;
    }
}

/// What one rollout record projects to, before the
/// [`CodexSessionEventParser`]'s held-header rule applies.
#[derive(Debug)]
struct ProjectedRecord {
    events: Vec<SessionFileEvent>,
    /// The working directory an injected `<environment_context>` user
    /// message in this record names.
    environment_cwd: Option<String>,
    /// Why the record projects to no event, when `events` is empty.
    no_event_reason: Option<CodexNoEventReason>,
}

impl ProjectedRecord {
    /// A record that carries no conversation, for a documented reason.
    fn no_event(reason: CodexNoEventReason) -> Self {
        Self {
            events: Vec::new(),
            environment_cwd: None,
            no_event_reason: Some(reason),
        }
    }
}

impl From<Vec<SessionFileEvent>> for ProjectedRecord {
    fn from(events: Vec<SessionFileEvent>) -> Self {
        Self {
            events,
            environment_cwd: None,
            no_event_reason: None,
        }
    }
}

/// A fragment Codex injects as one text item of a `user`-role message: model
/// context of Codex's own, not something the user typed
/// (`codex-rs/core/src/contextual_user_message.rs`,
/// `CONTEXTUAL_USER_FRAGMENTS`). Codex keeps every one of them out of the
/// transcript it shows (`docs/research/Codex-Session-File-Format.md`
/// § "Injected user messages" has the history and the census), so none
/// becomes a `UserMessage`. What each projects to depends on what it records:
///
/// | fragment                  | projects to                                   |
/// | ------------------------- | --------------------------------------------- |
/// | [`Self::EnvironmentContext`]  | nothing; its cwd fills a held header      |
/// | [`Self::UserInstructions`]    | nothing (prompt scaffolding)              |
/// | [`Self::Skill`]               | nothing (prompt scaffolding)              |
/// | [`Self::UserShellCommand`]    | `ToolUse` + `ToolResult`                  |
/// | [`Self::TurnAborted`]         | `Unknown`, carried raw                    |
/// | [`Self::SubagentNotification`] | `AgentMessage` (the sub-agent's report)  |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InjectedFragment {
    /// `<environment_context>`: terminal settings (cwd, shell, sandbox and
    /// approval policy, date) from openai/codex#2243 (2025-08-14). Every
    /// field it holds is also in the `turn_context` record (or, before 0.32,
    /// nowhere else but the cwd, which the parser lifts into the header).
    EnvironmentContext,
    /// The user's instructions (`AGENTS.md`, the `instructions` config):
    /// `<user_instructions>` until 0.53, then (openai/codex#6010, 0.54)
    /// `# AGENTS.md instructions for <dir>` … `</INSTRUCTIONS>`, and by 0.160
    /// `# AGENTS.md instructions` without the directory. Input to
    /// the model, like the `developer` messages (which also project to
    /// nothing); Codex's memory pipeline drops it as "prompt scaffolding
    /// rather than conversation content" (`is_memory_excluded_contextual_user_fragment`).
    UserInstructions,
    /// `<skill>`: a skill's `SKILL.md`, injected when the user names one. The
    /// same kind of scaffolding as [`Self::UserInstructions`] (Codex's memory
    /// drops both); the prompt that named the skill is a message of its own.
    Skill,
    /// `<user_shell_command>`: a command the user ran from the composer
    /// (`!cmd`), with its exit code, duration and output
    /// (`codex-rs/core/src/user_shell_command.rs`). It is a tool execution
    /// the user started, so it projects as one.
    UserShellCommand,
    /// `<turn_aborted>`: the marker Codex adds when the user interrupts a
    /// turn (`codex-rs/core/src/tasks/mod.rs`). Like `task_complete`, it is a
    /// turn boundary, so it is carried as an `Unknown` event with its raw
    /// record.
    TurnAborted,
    /// `<subagent_notification>`: a sub-agent's final status, which Codex
    /// delivers to the parent thread when the sub-agent finishes
    /// (`format_subagent_notification_message`,
    /// `codex-rs/core/src/session_prefix.rs`, from openai/codex#12152, 0.105).
    /// Its body is JSON, `{"agent_path", "status"}` (`agent_id` before
    /// openai/codex#15313, 0.117), where `status` is a serialized
    /// `AgentStatus`: `{"completed": <final message or null>}`,
    /// `{"errored": <message>}`, or a bare `"shutdown"`, `"interrupted"`, ...
    /// The completed status carries the sub-agent's final report, the text
    /// the parent acts on, so it becomes an `AgentMessage` from that agent,
    /// like an inter-agent `agent_message` response item, and is indexed;
    /// never the user's prompt. One this reader cannot read is carried as an
    /// `Unknown` event with its raw record.
    SubagentNotification,
}

impl InjectedFragment {
    /// Each fragment's open and close markers. `# AGENTS.md instructions`
    /// covers both the `… for <dir>` form and the later one without it.
    const MARKERS: &'static [(Self, &'static str, &'static str)] = &[
        (
            Self::EnvironmentContext,
            "<environment_context>",
            "</environment_context>",
        ),
        (
            Self::UserInstructions,
            "<user_instructions>",
            "</user_instructions>",
        ),
        (
            Self::UserInstructions,
            "# AGENTS.md instructions",
            "</INSTRUCTIONS>",
        ),
        (Self::Skill, "<skill>", "</skill>"),
        (
            Self::UserShellCommand,
            "<user_shell_command>",
            "</user_shell_command>",
        ),
        (Self::TurnAborted, "<turn_aborted>", "</turn_aborted>"),
        (
            Self::SubagentNotification,
            "<subagent_notification>",
            "</subagent_notification>",
        ),
    ];

    /// The fragment `text` is, when it is one whole.
    ///
    /// Requiring the complete outer wrapper keeps an ordinary prompt that
    /// merely mentions a marker a prompt, while covering the variations in
    /// the fields Codex puts inside. This mirrors Codex's
    /// `ContextualUserFragmentDefinition::matches_text`
    /// (`codex-rs/instructions/src/fragment.rs`): outer whitespace is
    /// ignored, marker case is ASCII-insensitive, and no particular separator
    /// between a marker and its body is required. Unlike Codex, the two
    /// markers may not overlap.
    fn of(text: &str) -> Option<Self> {
        let text = text.trim();
        let has = |marker: &str, at_start: bool| {
            let candidate = if at_start {
                text.get(..marker.len())
            } else {
                text.get(text.len().saturating_sub(marker.len())..)
            };
            candidate.is_some_and(|candidate| candidate.eq_ignore_ascii_case(marker))
        };
        Self::MARKERS
            .iter()
            .find(|(_, open, close)| {
                text.len() >= open.len() + close.len() && has(open, true) && has(close, false)
            })
            .map(|(fragment, _, _)| *fragment)
    }

    /// What this fragment, item `index` of the message at `line_offset`,
    /// projects to.
    fn entries(self, line_offset: u64, index: usize, text: &str) -> Vec<SessionEntryType> {
        match self {
            Self::EnvironmentContext | Self::UserInstructions | Self::Skill => Vec::new(),
            Self::UserShellCommand => match Self::user_shell_command(text) {
                Some((command, result)) => {
                    let tool_id = format!("user-shell-command-{line_offset}-{index}");
                    // Codex writes `Exit code: <n>` first in the result.
                    let is_error = result
                        .lines()
                        .find_map(|line| line.trim().strip_prefix("Exit code:"))
                        .and_then(|code| code.trim().parse::<i64>().ok())
                        .is_some_and(|code| code != 0);
                    vec![
                        SessionEntryType::ToolUse {
                            tool_name: "Bash".to_string(),
                            tool_id: Some(tool_id.clone()),
                            args: serde_json::json!({
                                "command": command,
                                "initiator": "user",
                            }),
                        },
                        SessionEntryType::ToolResult {
                            tool_id,
                            content: result.to_string(),
                            is_error,
                        },
                    ]
                }
                None => vec![SessionEntryType::Unknown {
                    description: "Codex user_shell_command without <command> and <result>".into(),
                }],
            },
            Self::TurnAborted => vec![SessionEntryType::Unknown {
                description: TURN_ABORTED_DESCRIPTION.into(),
            }],
            Self::SubagentNotification => vec![Self::subagent_notification(text).map_or_else(
                || SessionEntryType::Unknown {
                    description: "Codex subagent_notification without an agent and a status".into(),
                },
                |content| SessionEntryType::AgentMessage {
                    content,
                    is_thinking: false,
                },
            )],
        }
    }

    /// The message a `<subagent_notification>` fragment stands for:
    /// `Sub-agent <agent> <status>` and, when the status carries one, `:`
    /// and the sub-agent's final message or error on the following lines
    /// (the body's shape is [`Self::SubagentNotification`]'s). `None` when
    /// the body is not that JSON, or its status is of a form this reader
    /// does not know.
    fn subagent_notification(text: &str) -> Option<String> {
        let text = text.trim();
        // `of` matched the markers ASCII-case-insensitively, so slice by
        // their lengths rather than strip the exact spellings.
        let body = text.get(
            "<subagent_notification>".len()
                ..text.len().saturating_sub("</subagent_notification>".len()),
        )?;
        // The body is a JSON document inside the message's text, which the
        // line's own cost check counted as a string (SEC-681).
        let body: serde_json::Value = crate::session_watchers::parse_embedded_json(body.trim())?;
        let agent = ["agent_path", "agent_id"]
            .iter()
            .find_map(|key| body.get(*key).and_then(serde_json::Value::as_str))
            .filter(|agent| !agent.trim().is_empty())?;
        let (status, detail) = match body.get("status")? {
            // A unit variant: `pending_init`, `running`, `interrupted`,
            // `shutdown`, `not_found`.
            serde_json::Value::String(status) => match status.as_str() {
                "shutdown" => ("shut down".to_string(), None),
                other => (other.replace('_', " "), None),
            },
            serde_json::Value::Object(variant) if variant.len() == 1 => {
                let (status, detail) = variant.iter().next()?;
                match detail {
                    serde_json::Value::Null => (status.replace('_', " "), None),
                    serde_json::Value::String(detail) => {
                        (status.replace('_', " "), Some(detail.as_str()))
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(match detail.filter(|detail| !detail.trim().is_empty()) {
            Some(detail) => format!("Sub-agent {agent} {status}:\n{detail}"),
            None => format!("Sub-agent {agent} {status}."),
        })
    }

    /// The command and the result body of a `<user_shell_command>` fragment:
    /// `<command>\n{command}\n</command>\n<result>\n{result}\n</result>`.
    /// The command is the text up to the first `</command>`, and the result
    /// runs to the last `</result>`, since neither is escaped and the output
    /// may contain anything.
    fn user_shell_command(text: &str) -> Option<(&str, &str)> {
        let (_, rest) = text.split_once("<command>")?;
        let (command, rest) = rest.split_once("</command>")?;
        let (_, rest) = rest.split_once("<result>")?;
        let (result, _) = rest.rsplit_once("</result>")?;
        Some((command.trim(), result.trim()))
    }
}

/// How a watch loop reads its file: where it starts, how many bytes it reads
/// at a time ([`CodexSessionWatcher::read_chunk_bytes`]), and the test-only
/// pause before each read ([`CodexSessionWatcher::read_pause`]), and how
/// it waits at the end of the file ([`CodexSessionWatcher::tail_wake`]).
#[derive(Debug, Clone)]
struct WatchMode {
    start: WatchStart,
    read_chunk_bytes: usize,
    read_pause: Duration,
    tail_wake: TailWake,
}

/// Codex session file watcher.
///
/// This watcher monitors a Codex rollout session file (JSONL format) and emits
/// [`SessionFileEvent`]s as new entries are written by the Codex CLI.
///
/// # Implementation Details
///
/// Similar to the Claude Code watcher, this uses polling-based file monitoring
/// for cross-platform compatibility. The watcher tracks the current file position
/// and only reads new content.
#[derive(Debug)]
pub struct CodexSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Current byte offset in the file
    offset: Arc<AtomicU64>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    /// A pause before every read after the first, for the tests that show a
    /// one-shot read does not depend on how fast the watcher runs (a starved
    /// watcher on a loaded host). Always zero outside those tests.
    read_pause: Duration,
    /// Bytes per read: [`READ_CHUNK_BYTES`] for a live tail, and
    /// [`COMPLETE_READ_CHUNK_BYTES`] once the source is declared complete.
    read_chunk_bytes: usize,
    /// How the watch loop waits at the end of the file for more
    /// ([`SessionFileWatcher::set_tail_wake`]).
    tail_wake: TailWake,
    /// Shutdown signal sender
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl CodexSessionWatcher {
    /// Create a new Codex session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the rollout JSONL file to watch
    ///
    /// # Note
    ///
    /// The file does not need to exist when the watcher is created.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            parse_failures: EntryParseFailures::new(),
            read_pause: Duration::ZERO,
            read_chunk_bytes: READ_CHUNK_BYTES,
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

    /// Project one complete Codex rollout record into semantic events, with
    /// the working directory its injected environment context names (which
    /// the [`CodexSessionEventParser`] gives to a header that has none).
    ///
    /// Most entry types produce a single event, but `LocalShellCall` entries
    /// with output produce two events: a `ToolUse` followed by a `ToolResult`.
    /// This allows consumers to see both the tool invocation and its result.
    /// Records that carry no conversation produce no events, each for a
    /// documented [`CodexNoEventReason`]. A record of a type this reader does
    /// not know is handed on as one `Unknown` event with its raw line, never
    /// refused. Byte framing and the per-session held-header rule belong to
    /// [`CodexSessionEventParser`], which is the reusable public API.
    fn project_record(line_offset: u64, json_line: &str) -> SessionWatcherResult<ProjectedRecord> {
        let raw_value: serde_json::Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse Codex rollout JSON: {}", e),
            })?;
        Self::project_value(line_offset, json_line, &raw_value)
    }

    /// Why `record`, one parsed rollout line, projects to no event.
    ///
    /// `None` when the record projects to at least one event, or is refused.
    /// The answer comes from the same projection the watcher runs, so it can
    /// never disagree with what the reader does. The import audit uses it to
    /// tell a record skipped by design from a lost one
    /// (`specs/Fleet-Session-Archive.md` §6).
    pub fn no_event_reason(record: &serde_json::Value) -> Option<CodexNoEventReason> {
        match Self::project_value(0, "", record) {
            Ok(projected) if projected.events.is_empty() => projected.no_event_reason,
            Ok(_) | Err(_) => None,
        }
    }

    /// Why `record`, one parsed rollout line that this reader hands on only
    /// as `Unknown` events, is not converted, or `None` when it converts,
    /// projects to no event ([`Self::no_event_reason`]), or is of a type
    /// the reader does not know.
    ///
    /// These are the records `docs/research/Codex-Session-File-Format.md`
    /// keeps as `Unknown` with their raw line on purpose ("Event messages",
    /// "Injected user messages"): `event_msg/task_complete` and a
    /// `<turn_aborted>` fragment end a turn ([`IgnoredRecordReason::TurnBoundary`]),
    /// `event_msg/thread_rolled_back` undoes turns
    /// ([`IgnoredRecordReason::Rollback`]), and `event_msg/error` is an error
    /// Codex showed ([`IgnoredRecordReason::ErrorNotice`]). The import audit
    /// counts them as `ignored` under that reason, so that `unknown` is only
    /// what the reader does not recognise.
    pub fn carried_reason(record: &serde_json::Value) -> Option<IgnoredRecordReason> {
        let projected = Self::project_value(0, "", record).ok()?;
        let unknown_only = !projected.events.is_empty()
            && projected
                .events
                .iter()
                .all(|event| matches!(event.entry_type, SessionEntryType::Unknown { .. }));
        if !unknown_only {
            return None;
        }
        let payload_type = record.pointer("/payload/type").and_then(serde_json::Value::as_str);
        match (
            record.get("type").and_then(serde_json::Value::as_str),
            payload_type,
        ) {
            (Some("event_msg"), Some("task_complete")) => Some(IgnoredRecordReason::TurnBoundary),
            (Some("event_msg"), Some("thread_rolled_back")) => Some(IgnoredRecordReason::Rollback),
            (Some("event_msg"), Some("error")) => Some(IgnoredRecordReason::ErrorNotice),
            _ if projected.events.iter().all(|event| {
                matches!(&event.entry_type, SessionEntryType::Unknown { description }
                    if description == TURN_ABORTED_DESCRIPTION)
            }) =>
            {
                Some(IgnoredRecordReason::TurnBoundary)
            }
            _ => None,
        }
    }

    /// Whether `record`, one parsed rollout line, is a record Codex writes
    /// that carries no conversation: a `session_meta` header, a record that
    /// projects to no event by design ([`Self::no_event_reason`], such as the
    /// injected instructions and environment context of a session that never
    /// got a prompt), or one carried raw by design ([`Self::carried_reason`]).
    ///
    /// A file whose records are all of these is an empty Codex session, not a
    /// file of the wrong kind (`specs/Native-Session-Migration.md` R2): this
    /// is Codex's pinned record vocabulary, listed in
    /// `docs/research/Codex-Session-File-Format.md` under "Records that
    /// convert to no event". A record of a type the reader does not know, or
    /// one it rejects, is not one of them, and neither is a record of the
    /// user's input that projects to no event ([`Self::carries_user_input`]).
    pub fn is_non_conversational_record(record: &serde_json::Value) -> bool {
        match Self::project_value(0, "", record) {
            Ok(projected) if projected.events.is_empty() => {
                projected.no_event_reason.is_some() && !Self::carries_user_input(record)
            }
            Ok(projected) => {
                projected
                    .events
                    .iter()
                    .all(|event| matches!(event.entry_type, SessionEntryType::SessionHeader { .. }))
                    || Self::carried_reason(record).is_some()
            }
            Err(_) => false,
        }
    }

    /// Whether `record`, one parsed rollout line, holds input the user gave:
    /// an `event_msg/user_message` (the UI copy of a prompt), or a user
    /// `message` (a `response_item` payload, or an older bare line) that is
    /// not made only of context Codex injected ([`InjectedFragment`]).
    ///
    /// Such a record may project to no event: the UI copy converts from the
    /// `response_item` Codex persists before it
    /// (`record_user_prompt_and_emit_turn_item`), and an image-only prompt
    /// has no text. A rollout with no conversation event that holds one has
    /// therefore lost or could not convert a prompt (the event without its
    /// response item, or a prompt of images only), and is never an empty
    /// session (`specs/Native-Session-Migration.md` R2).
    pub fn carries_user_input(record: &serde_json::Value) -> bool {
        let str_at = |value: &serde_json::Value, pointer: &str| {
            value.pointer(pointer).and_then(serde_json::Value::as_str).map(str::to_owned)
        };
        let message = match str_at(record, "/type").as_deref() {
            Some("event_msg") => {
                return str_at(record, "/payload/type").as_deref() == Some("user_message");
            }
            Some("response_item") => record.get("payload"),
            Some("message") => Some(record),
            _ => None,
        };
        message.is_some_and(|message| {
            Self::is_user_message(message) && !Self::is_injected_context_only(message)
        })
    }

    /// Whether every item of a message's `content` is a text item that is an
    /// [`InjectedFragment`] or blank, and one at least is a fragment: the
    /// message holds nothing the user typed or attached.
    fn is_injected_context_only(payload: &serde_json::Value) -> bool {
        let is_context =
            |text: &str| text.trim().is_empty() || InjectedFragment::of(text).is_some();
        let items_are_context = match payload.get("content") {
            Some(serde_json::Value::String(text)) => is_context(text),
            Some(serde_json::Value::Array(items)) => items.iter().all(|item| {
                item.get("text").and_then(serde_json::Value::as_str).is_some_and(is_context)
            }),
            _ => false,
        };
        items_are_context && Self::has_injected_fragment(payload)
    }

    /// The `type` tags still read through [`CodexRolloutLine`]: the
    /// enveloped `message`, `local_shell_call`, `function_call` and
    /// `function_call_output` lines Agent Harbor's own older writers
    /// produced. (`session_meta`, `response_item` and `event_msg`, its other
    /// variants, are projected before that fallback.) A record of one of
    /// these types that does not deserialize is a real parse failure; a
    /// record of any other type is handed on as unknown.
    const ROLLOUT_LINE_FALLBACK_TYPES: &'static [&'static str] = &[
        "message",
        "local_shell_call",
        "function_call",
        "function_call_output",
    ];

    /// The `event_msg` types, besides `task_complete`, that no response item
    /// mirrors and that are carried as an `Unknown` event with their raw
    /// line (`docs/research/Codex-Session-File-Format.md` § "Event
    /// messages"):
    ///
    /// - `thread_rolled_back` (`{"num_turns"}`): the user rolled the last
    ///   turns back. Codex leaves those turns in the append-only rollout and
    ///   drops them when it rebuilds the history, so the marker is what says
    ///   that the turns before it were undone. No AHR event represents a
    ///   rollback.
    /// - `error` (`{"message", "codex_error_info"}`): an error Codex showed
    ///   the user (a stream failure, a usage limit), often the reason a turn
    ///   or the session ended. It is in no response item.
    const CARRIED_EVENT_MSG_TYPES: &'static [&'static str] = &["thread_rolled_back", "error"];

    /// Project one parsed rollout record. See [`Self::project_entry`].
    fn project_value(
        line_offset: u64,
        json_line: &str,
        raw_value: &serde_json::Value,
    ) -> SessionWatcherResult<ProjectedRecord> {
        match raw_value.get("type").and_then(|value| value.as_str()) {
            Some("session_meta") => {
                return Ok(
                    match Self::parse_current_session_meta(line_offset, json_line, raw_value) {
                        Some(event) => vec![event].into(),
                        None => ProjectedRecord::no_event(CodexNoEventReason::Incomplete),
                    },
                );
            }
            Some("event_msg")
                if raw_value.pointer("/payload/type").and_then(serde_json::Value::as_str)
                    == Some("task_complete") =>
            {
                let mut event = SessionFileEvent::new(
                    format!("turn-complete-{line_offset}"),
                    SessionEntryType::Unknown {
                        description: "Codex task_complete".into(),
                    },
                    line_offset,
                    AgentType::Codex,
                );
                event.raw_json = Some(json_line.to_owned());
                return Ok(vec![event].into());
            }
            Some("event_msg") => {
                if let Some(event_type) = raw_value
                    .pointer("/payload/type")
                    .and_then(serde_json::Value::as_str)
                    .filter(|event_type| Self::CARRIED_EVENT_MSG_TYPES.contains(event_type))
                {
                    let mut event = SessionFileEvent::new(
                        format!("codex-{}", Uuid::new_v4()),
                        SessionEntryType::Unknown {
                            description: format!("Codex event_msg: {event_type}"),
                        },
                        line_offset,
                        AgentType::Codex,
                    );
                    event.raw_json = Some(json_line.to_owned());
                    return Ok(vec![event].into());
                }
                if let Some(reason) = Self::non_conversational_reason("event_msg", raw_value) {
                    return Ok(ProjectedRecord::no_event(reason));
                }
            }
            Some("response_item") => {
                let Some(payload) = raw_value.get("payload") else {
                    return Ok(ProjectedRecord::no_event(CodexNoEventReason::Incomplete));
                };
                return Ok(Self::project_response_item(line_offset, json_line, payload));
            }
            // A pre-0.32 rollout persists each `ResponseItem` bare, with its
            // own `type` tag and no `timestamp`/`payload` envelope.
            Some(item_type) if Self::is_legacy_bare_response_item(item_type, raw_value) => {
                return Ok(Self::project_response_item(
                    line_offset,
                    json_line,
                    raw_value,
                ));
            }
            // Untyped records only exist in pre-0.32 rollouts: the
            // `SessionMeta` header and `record_type` state snapshots.
            None => {
                if let Some(projected) =
                    Self::parse_legacy_untyped_line(line_offset, json_line, raw_value)
                {
                    return Ok(projected);
                }
            }
            Some(record_type) => {
                if let Some(reason) = Self::non_conversational_reason(record_type, raw_value) {
                    return Ok(ProjectedRecord::no_event(reason));
                }
                // A Codex record (it has the `type` + `payload` envelope) of
                // a type this reader does not know: Codex adds record types
                // often (0.143 `world_state`, 0.144 the inter-agent
                // metadata, 0.153 `token_usage_record`). It is handed on
                // with its raw line, for the audit to report and an import
                // to carry, instead of failing the record. A line without
                // the envelope is not a Codex record and still fails below.
                if !Self::ROLLOUT_LINE_FALLBACK_TYPES.contains(&record_type)
                    && raw_value.get("payload").is_some()
                {
                    return Ok(vec![Self::unknown_record_event(
                        line_offset,
                        json_line,
                        record_type,
                    )]
                    .into());
                }
            }
        }

        let line = CodexRolloutLine::deserialize(raw_value).map_err(|e| {
            SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse CodexRolloutLine: {}", e),
            }
        })?;

        let mut events = Vec::new();

        // Convert the entry type and check if we need to emit additional events
        match &line.item {
            CodexRolloutItem::LocalShellCall { payload } => {
                // Always emit ToolUse for the shell call
                let tool_use_event_id = format!("codex-{}", Uuid::new_v4());
                let tool_use = SessionEntryType::ToolUse {
                    tool_name: "Bash".to_string(),
                    tool_id: Some(payload.call_id.clone()),
                    args: serde_json::json!({
                        "command": payload.action.command,
                        "cwd": payload.action.cwd,
                        "status": payload.status,
                    }),
                };

                let mut tool_use_event = SessionFileEvent::new(
                    tool_use_event_id,
                    tool_use,
                    line_offset,
                    AgentType::Codex,
                );
                tool_use_event.raw_json = Some(json_line.to_string());
                events.push(tool_use_event);

                // Terminal `local_shell_call` entries are complete once their
                // status is terminal. Codex may omit `output` for successful
                // file edits or quiet shell commands, but consumers still need
                // the matching ToolResult to close the tool call.
                if payload.output.is_some()
                    || payload.status == "completed"
                    || payload.status == "failed"
                {
                    let tool_result_event_id = format!("codex-{}", Uuid::new_v4());
                    let is_error = payload.status == "failed";
                    let tool_result = SessionEntryType::ToolResult {
                        tool_id: payload.call_id.clone(),
                        content: payload.output.clone().unwrap_or_default(),
                        is_error,
                    };

                    let mut tool_result_event = SessionFileEvent::new(
                        tool_result_event_id,
                        tool_result,
                        line_offset,
                        AgentType::Codex,
                    );
                    tool_result_event.raw_json = Some(json_line.to_string());
                    events.push(tool_result_event);
                }
            }
            CodexRolloutItem::Message { payload } => {
                // Check for tool_result content blocks in messages
                let entry_type = Self::convert_message_entry(payload);
                let event_id = format!("codex-{}", Uuid::new_v4());
                let mut event =
                    SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::Codex);
                event.raw_json = Some(json_line.to_string());
                events.push(event);
            }
            _ => {
                // For all other entry types, emit a single event
                let entry_type = Self::convert_entry_type(&line.item);
                let event_id = format!("codex-{}", Uuid::new_v4());
                let mut event =
                    SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::Codex);
                event.raw_json = Some(json_line.to_string());
                events.push(event);
            }
        }

        Ok(events.into())
    }

    /// The events of one record, without the parser's held-header rule.
    #[cfg(test)]
    fn project_entry(
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        Self::project_record(line_offset, json_line).map(|record| record.events)
    }

    #[cfg(test)]
    fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        Self::project_entry(line_offset, json_line)
    }

    fn parse_current_session_meta(
        line_offset: u64,
        json_line: &str,
        raw_value: &serde_json::Value,
    ) -> Option<SessionFileEvent> {
        let payload = raw_value.get("payload")?;
        let meta = payload.get("meta").unwrap_or(payload);
        let session_id = meta.get("id").and_then(|value| value.as_str())?;
        let cwd = meta.get("cwd").and_then(|value| value.as_str()).unwrap_or_default();

        let mut event = SessionFileEvent::new(
            format!("codex-{}", Uuid::new_v4()),
            SessionEntryType::SessionHeader {
                session_id: session_id.to_string(),
                cwd: cwd.to_string(),
                metadata: Self::normalized_session_meta_metadata(payload, meta),
            },
            line_offset,
            AgentType::Codex,
        );
        event.raw_json = Some(json_line.to_string());
        Some(event)
    }

    fn normalized_session_meta_metadata(
        payload: &serde_json::Value,
        meta: &serde_json::Value,
    ) -> serde_json::Value {
        let mut metadata = payload.clone();

        if let Some(metadata_object) = metadata.as_object_mut() {
            if let Some(meta_object) = meta.as_object() {
                for (key, value) in meta_object {
                    metadata_object.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        } else {
            metadata = meta.clone();
        }

        metadata
    }

    /// Project one `ResponseItem` (the `payload` of a current
    /// `response_item` line, or a bare legacy line) to its events (one,
    /// except for a user message with [`InjectedFragment`]s), and take the
    /// cwd from an injected environment context.
    fn project_response_item(
        line_offset: u64,
        json_line: &str,
        payload: &serde_json::Value,
    ) -> ProjectedRecord {
        let environment_cwd = Self::environment_context_cwd(payload);
        let (entries, no_event_reason) =
            match Self::injected_user_message_entries(line_offset, payload) {
                Some(entries) => {
                    let reason = entries.is_empty().then(|| Self::injected_context_reason(payload));
                    (entries, reason)
                }
                None => match Self::response_item_entries(line_offset, payload) {
                    Ok(entries) => (entries, None),
                    Err(reason) => (Vec::new(), Some(reason)),
                },
            };
        let events = entries
            .into_iter()
            .map(|entry_type| {
                let mut event = SessionFileEvent::new(
                    format!("codex-{}", Uuid::new_v4()),
                    entry_type,
                    line_offset,
                    AgentType::Codex,
                );
                event.raw_json = Some(json_line.to_string());
                event
            })
            .collect();
        ProjectedRecord {
            events,
            environment_cwd,
            no_event_reason,
        }
    }

    /// Why a user message made only of [`InjectedFragment`]s that project to
    /// nothing yields no event: `environment-context` when every fragment in
    /// it is the environment context, `injected-context` otherwise (user
    /// instructions, a skill, or a mix).
    fn injected_context_reason(payload: &serde_json::Value) -> CodexNoEventReason {
        if Self::message_text_items(payload)
            .filter_map(InjectedFragment::of)
            .all(|fragment| fragment == InjectedFragment::EnvironmentContext)
        {
            CodexNoEventReason::EnvironmentContext
        } else {
            CodexNoEventReason::InjectedContext
        }
    }

    /// Why a top-level record of `record_type` carries no conversation, or
    /// `None` when it may. The decisions are documented in
    /// `docs/research/Codex-Session-File-Format.md` § "Records that convert
    /// to no event".
    fn non_conversational_reason(
        record_type: &str,
        raw_value: &serde_json::Value,
    ) -> Option<CodexNoEventReason> {
        match record_type {
            // Model and runtime state rather than a conversation turn. Codex
            // 0.143 added `world_state`, and 0.153.3 persists response, turn
            // and thread token counters as `token_usage_record`.
            "turn_context" | "compacted" | "world_state" | "token_usage_record" => {
                Some(CodexNoEventReason::RuntimeState)
            }
            // `{"payload": {"trigger_turn": bool}}`, written by Codex
            // 0.144 onwards just before the `response_item` that carries an
            // inter-agent message (`Session::record_inter_agent_communication`
            // persists `InterAgentCommunicationMetadata` then the item, in
            // `codex-rs/core/src/session/mod.rs`). It only says whether that
            // message started a turn for its recipient.
            "inter_agent_communication_metadata" => Some(CodexNoEventReason::InterAgentMetadata),
            "event_msg" => Some(
                match raw_value.pointer("/payload/type").and_then(serde_json::Value::as_str) {
                    // The UI copy of a prompt. Codex persists the prompt as a
                    // `response_item` user message first, then emits this
                    // event (`record_user_prompt_and_emit_turn_item`, every
                    // release from 0.128.0 to 0.162.1); the prompt converts
                    // from the response item, once.
                    Some("user_message")
                        if raw_value
                            .pointer("/payload/message")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|message| !message.is_empty()) =>
                    {
                        CodexNoEventReason::UserMessageEvent
                    }
                    // An image- or audio-only prompt: no text to convert.
                    Some("user_message") => CodexNoEventReason::EmptyContent,
                    _ => CodexNoEventReason::UiEvent,
                },
            ),
            _ => None,
        }
    }

    /// One `Unknown` event carrying a record of a type this reader does not
    /// know, so the record reaches the audit and the import with its raw line.
    fn unknown_record_event(
        line_offset: u64,
        json_line: &str,
        record_type: &str,
    ) -> SessionFileEvent {
        let mut event = SessionFileEvent::new(
            format!("codex-{}", Uuid::new_v4()),
            SessionEntryType::Unknown {
                description: format!("Codex rollout record type: {record_type}"),
            },
            line_offset,
            AgentType::Codex,
        );
        event.raw_json = Some(json_line.to_string());
        event
    }

    /// The `ResponseItem` type tags a pre-0.32 rollout persisted bare.
    ///
    /// Codex filtered what it wrote with `is_persisted_response_item`
    /// (`codex-rs/core/src/rollout/policy.rs` before openai/codex#3380):
    /// `message`, `reasoning`, `local_shell_call`, `function_call`,
    /// `function_call_output`, `custom_tool_call` and
    /// `custom_tool_call_output`. `web_search_call` is listed as well so a
    /// rollout from a fork that persisted it is not refused.
    const LEGACY_BARE_RESPONSE_ITEM_TYPES: &'static [&'static str] = &[
        "message",
        "reasoning",
        "local_shell_call",
        "function_call",
        "function_call_output",
        "custom_tool_call",
        "custom_tool_call_output",
        "web_search_call",
    ];

    /// Is this line a bare legacy `ResponseItem`?
    ///
    /// The `payload` check keeps the envelope shapes Agent Harbor's own older
    /// writers produced (`{"timestamp", "type": "message", "payload"}`) on
    /// their [`CodexRolloutLine`] path.
    fn is_legacy_bare_response_item(item_type: &str, raw_value: &serde_json::Value) -> bool {
        raw_value.get("payload").is_none()
            && Self::LEGACY_BARE_RESPONSE_ITEM_TYPES.contains(&item_type)
    }

    /// Project an untyped pre-0.32 rollout line, or `None` when it is neither
    /// legacy shape (the caller then reports it as unparseable).
    ///
    /// - `{"record_type": "state", ...}`: a `SessionStateSnapshot` (empty, or
    ///   `previous_response_id` in May–July 2025 builds). It is resume
    ///   bookkeeping for the Responses API, not conversation, so it projects
    ///   to no event, exactly as Codex's own resume skipped it.
    /// - The first line, `SessionMetaWithGit`: `id` (the conversation UUID),
    ///   `timestamp`, `instructions` and an optional `git`
    ///   (`commit_hash`, `branch`, `repository_url`). It becomes the
    ///   `SessionHeader`. The header records no working directory: the
    ///   [`CodexSessionEventParser`] holds it until the injected environment
    ///   context supplies one. Its timestamp is the session's start, so it
    ///   stamps the event.
    fn parse_legacy_untyped_line(
        line_offset: u64,
        json_line: &str,
        raw_value: &serde_json::Value,
    ) -> Option<ProjectedRecord> {
        // Only `state` is known; any other `record_type` is refused so that
        // the audit surfaces it instead of it vanishing as a no-event line.
        if let Some(record_type) = raw_value.get("record_type") {
            return (record_type.as_str() == Some("state"))
                .then_some(ProjectedRecord::no_event(CodexNoEventReason::StateSnapshot));
        }
        if raw_value.get("payload").is_some() {
            return None;
        }
        let session_id = raw_value.get("id").and_then(serde_json::Value::as_str)?;
        let mut event = SessionFileEvent::new(
            format!("codex-{}", Uuid::new_v4()),
            SessionEntryType::SessionHeader {
                session_id: session_id.to_string(),
                cwd: String::new(),
                metadata: raw_value.clone(),
            },
            line_offset,
            AgentType::Codex,
        );
        // Codex formatted this as `...Z` but, from May 13 2025
        // (openai/codex#922), from the local clock: it can be off by the
        // host's UTC offset, which the file does not record.
        if let Some(started_at) = raw_value
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        {
            event.detected_at = started_at.with_timezone(&chrono::Utc);
        }
        event.raw_json = Some(json_line.to_string());
        Some(vec![event].into())
    }

    /// The semantic entries a `response_item` payload carries, or why it
    /// carries none.
    ///
    /// Most payloads give one entry. A hosted tool the Responses API ran
    /// itself (`web_search_call`, `image_generation_call`) is persisted as
    /// one completed item and gives its `ToolUse` and `ToolResult` together.
    /// Every `ResponseItem` variant up to Codex 0.163.0
    /// (`codex-rs/protocol/src/models.rs`) has a decision here, documented in
    /// `docs/research/Codex-Session-File-Format.md` § "Response items"; a
    /// payload type this reader does not know is still handed on as an
    /// `Unknown` event with its raw line.
    fn response_item_entries(
        line_offset: u64,
        payload: &serde_json::Value,
    ) -> Result<Vec<SessionEntryType>, CodexNoEventReason> {
        let payload_type = payload.get("type").and_then(|value| value.as_str()).unwrap_or("");
        let text = |key: &str| payload.get(key).and_then(serde_json::Value::as_str);
        let call_id = || text("call_id").unwrap_or_default().to_string();

        let entry = match payload_type {
            "message" => Self::convert_response_item_message(payload)?,
            "function_call" => {
                let tool_name = text("name").unwrap_or("unknown");
                let arguments = text("arguments").unwrap_or("{}");
                let args = crate::session_watchers::parse_embedded_json(arguments)
                    .unwrap_or_else(|| serde_json::json!({ "raw": arguments }));

                SessionEntryType::ToolUse {
                    tool_name: tool_name.to_string(),
                    tool_id: Some(call_id()),
                    args,
                }
            }
            // A freeform tool (`apply_patch`, the 0.144+ `exec`, ...): its
            // input is free text, not JSON arguments
            // (`ResponseItem::CustomToolCall`; `apply_patch` from
            // openai/codex#2576, 2025-08-22).
            // It is kept whole as `args.input`, so the patch or the script
            // is what the session's index text holds for the call.
            "custom_tool_call" => SessionEntryType::ToolUse {
                tool_name: text("name").unwrap_or("unknown").to_string(),
                tool_id: Some(call_id()),
                args: serde_json::json!({ "input": text("input").unwrap_or_default() }),
            },
            // Both outputs share `FunctionCallOutputPayload`'s wire form: a
            // string, or an array of content items.
            "function_call_output" | "custom_tool_call_output" => SessionEntryType::ToolResult {
                tool_id: call_id(),
                content: Self::tool_output_text(payload.get("output")),
                is_error: false,
            },
            // The tool search of Codex 0.115 onwards
            // (openai/codex#14274): `arguments` (`{"query"}`) and, in the
            // output, the `tools` it found. Codex pairs the two by
            // `call_id` (`ensure_call_outputs_present`); a pair without one
            // cannot be paired, so it is carried raw rather than left as a
            // call that never completes or a result that completes nothing.
            "tool_search_call" | "tool_search_output" if text("call_id").is_none() => {
                SessionEntryType::Unknown {
                    description: format!("Codex {payload_type} without a call_id"),
                }
            }
            "tool_search_call" => SessionEntryType::ToolUse {
                tool_name: "tool_search".to_string(),
                tool_id: Some(call_id()),
                args: payload.get("arguments").cloned().unwrap_or(serde_json::Value::Null),
            },
            "tool_search_output" => SessionEntryType::ToolResult {
                tool_id: call_id(),
                content: payload.get("tools").map(serde_json::Value::to_string).unwrap_or_default(),
                is_error: text("status") == Some("failed"),
            },
            "web_search_call" | "image_generation_call" => {
                return Ok(Self::hosted_tool_entries(
                    line_offset,
                    payload_type,
                    payload,
                ));
            }
            "agent_message" => Self::convert_agent_message(payload)?,
            "local_shell_call" => {
                let status = text("status").unwrap_or_default();
                let action = payload.get("action");
                // Codex's `LocalShellExecAction` records `command` as an argv
                // array and the directory as `working_directory`
                // (`codex-rs/protocol/src/models.rs`); Agent Harbor's own
                // writers used a command string and `cwd`.
                let command = match action.and_then(|action| action.get("command")) {
                    Some(serde_json::Value::String(command)) => command.clone(),
                    Some(serde_json::Value::Array(argv)) => {
                        shell_words::join(argv.iter().map(|arg| arg.as_str().unwrap_or_default()))
                    }
                    _ => String::new(),
                };
                let cwd = action
                    .and_then(|action| {
                        action.get("cwd").or_else(|| action.get("working_directory"))
                    })
                    .and_then(|value| value.as_str());

                SessionEntryType::ToolUse {
                    tool_name: "Bash".to_string(),
                    tool_id: Some(call_id()),
                    args: serde_json::json!({
                        "command": command,
                        "cwd": cwd,
                        "status": status,
                    }),
                }
            }
            "reasoning" => {
                let content = payload
                    .get("content")
                    .and_then(Self::response_item_text_from_value)
                    .or_else(|| {
                        payload.get("summary").and_then(Self::response_item_text_from_value)
                    })
                    .unwrap_or_default();

                // Reasoning with only `encrypted_content` (opaque, server
                // encrypted) has no text to convert.
                if content.is_empty() {
                    return Err(CodexNoEventReason::UnreadableReasoning);
                }
                SessionEntryType::AgentMessage {
                    content,
                    is_thinking: true,
                }
            }
            // The harness's undo checkpoint, a git commit of the worktree
            // (`ghost_commit`: `id`, `parent`, the untracked files and
            // directories it left out), written from 0.51 (openai/codex#5618) until 0.126
            // (openai/codex#19481 removed ghost snapshots, 2026-04-27).
            "ghost_snapshot" => return Err(CodexNoEventReason::GhostSnapshot),
            // Tool definitions Codex adds to the model's context mid-thread
            // (`role: developer`, `tools[]`): instructions, like a
            // developer message.
            "additional_tools" => return Err(CodexNoEventReason::Instructions),
            // Model state: a reasoning-effort change, and the opaque
            // (server-encrypted) summaries a compaction replaces the history
            // with. `compaction_summary` is the older name of `compaction`.
            // `compaction_trigger` is never persisted (`should_persist_response_item`).
            "configuration_update"
            | "compaction"
            | "compaction_summary"
            | "context_compaction"
            | "compaction_trigger" => return Err(CodexNoEventReason::RuntimeState),
            other => SessionEntryType::Unknown {
                description: format!("Codex response_item type: {other}"),
            },
        };
        Ok(vec![entry])
    }

    /// The text of a `function_call_output` or `custom_tool_call_output`
    /// `output`, which Codex writes as `FunctionCallOutputPayload`: a plain
    /// string or an array of content items
    /// (`FunctionCallOutputBody`, `codex-rs/protocol/src/models.rs`). The
    /// text items are joined with newlines, as Codex's own
    /// `FunctionCallOutputBody::to_text` does; an image or audio item has no
    /// text and stays only in the raw record. Any other shape (an object of
    /// an older writer, with `content`, or something unforeseen) is kept as
    /// its `content` or its JSON, never dropped.
    fn tool_output_text(output: Option<&serde_json::Value>) -> String {
        match output {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(serde_json::Value::String(text)) => text.clone(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter(|item| {
                    item.get("type").and_then(serde_json::Value::as_str) == Some("input_text")
                })
                .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
                .filter(|text| !text.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
            Some(other) => other
                .get("content")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| other.to_string()),
        }
    }

    /// The `ToolUse` and `ToolResult` of a tool the Responses API runs itself
    /// (`web_search_call`, `image_generation_call`). Codex persists the item
    /// once, when the API reports it done (`response.output_item.done`), so
    /// the one record is both the call and its completion. Neither records a
    /// `call_id`: the tool id is the item's `id` when it has one and is
    /// otherwise made from the record's offset, which is unique in the file.
    ///
    /// - `web_search_call`: `status` and `action` (`search` with `query`
    ///   and/or `queries`, `open_page` with `url`, `find_in_page` with `url`
    ///   and `pattern`; `WebSearchAction`). The action is the call's
    ///   arguments, so its queries and URLs are indexed. The search results
    ///   are not persisted; the result is the status.
    /// - `image_generation_call`: `status`, `revised_prompt` and `result`,
    ///   the generated image as base64. The prompt is the call's arguments;
    ///   the image stays only in the raw record, and the result is the
    ///   status.
    fn hosted_tool_entries(
        line_offset: u64,
        payload_type: &str,
        payload: &serde_json::Value,
    ) -> Vec<SessionEntryType> {
        let tool = payload_type.strip_suffix("_call").unwrap_or(payload_type);
        let status = payload.get("status").and_then(serde_json::Value::as_str);
        let args = match payload_type {
            "image_generation_call" => serde_json::json!({
                "revised_prompt": payload.get("revised_prompt"),
            }),
            _ => payload.get("action").cloned().unwrap_or_else(|| serde_json::json!({})),
        };
        let tool_id = payload
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map_or_else(|| format!("codex-{tool}-{line_offset}"), str::to_string);
        vec![
            SessionEntryType::ToolUse {
                tool_name: tool.to_string(),
                tool_id: Some(tool_id.clone()),
                args,
            },
            SessionEntryType::ToolResult {
                tool_id,
                content: status.unwrap_or_default().to_string(),
                is_error: status == Some("failed"),
            },
        ]
    }

    /// A message between two agents of a Codex multi-agent thread
    /// (`ResponseItem::AgentMessage`, 0.144 onwards): `author` and
    /// `recipient` are agent paths (`/root`, `/root/<task>`), and `content`
    /// is `input_text` items or, in multi-agent v2 (openai/codex#26210), an
    /// `input_text` header (`Message Type`, `Task name`, `Sender`) followed by
    /// an `encrypted_content` body only the model can read
    /// (`InterAgentCommunication::to_model_input_item`).
    ///
    /// It becomes an `AgentMessage`, not a `UserMessage`: another agent
    /// wrote it, not the user, and Codex's own transcript treats it as
    /// assistant text (`codex-rs/guardian-context/src/transcript.rs`). The
    /// first line names the sender and the recipient, so both are searchable;
    /// an encrypted body is marked where it stood, and kept in the raw record.
    fn convert_agent_message(
        payload: &serde_json::Value,
    ) -> Result<SessionEntryType, CodexNoEventReason> {
        let field = |key: &str| {
            payload.get(key).and_then(serde_json::Value::as_str).unwrap_or("unknown agent")
        };
        let parts: Vec<&str> = payload
            .get("content")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(
                |item| match item.get("type").and_then(serde_json::Value::as_str) {
                    Some("encrypted_content") => Some(Self::ENCRYPTED_AGENT_MESSAGE_MARKER),
                    _ => item.get("text").and_then(serde_json::Value::as_str),
                },
            )
            .filter(|text| !text.trim().is_empty())
            .collect();
        if parts.is_empty() {
            return Err(CodexNoEventReason::EmptyContent);
        }
        Ok(SessionEntryType::AgentMessage {
            content: format!(
                "Message from {} to {}:\n{}",
                field("author"),
                field("recipient"),
                parts.join("\n")
            ),
            is_thinking: false,
        })
    }

    /// What stands for the encrypted body of a multi-agent v2 message.
    const ENCRYPTED_AGENT_MESSAGE_MARKER: &'static str = "[encrypted message body]";

    fn convert_response_item_message(
        payload: &serde_json::Value,
    ) -> Result<SessionEntryType, CodexNoEventReason> {
        let role = payload.get("role").and_then(|value| value.as_str()).unwrap_or("assistant");
        let content = payload
            .get("content")
            .and_then(Self::response_item_text_from_value)
            .unwrap_or_default();

        if content.is_empty() {
            return Err(CodexNoEventReason::EmptyContent);
        }

        match role {
            // A user message that holds a fragment Codex injected is
            // projected item by item (`project_response_item`); here, on the
            // single-entry path, it carries no user prompt.
            "user" if Self::has_injected_fragment(payload) => {
                Err(Self::injected_context_reason(payload))
            }
            "user" => Ok(SessionEntryType::UserMessage { content }),
            "assistant" => Ok(SessionEntryType::AgentMessage {
                content,
                is_thinking: false,
            }),
            // Current rollouts persist the assembled developer instructions as
            // another response-item message. They are inputs to the model, not
            // assistant output, so they must not become recorded Thoughts.
            "developer" | "system" => Err(CodexNoEventReason::Instructions),
            _ => Err(CodexNoEventReason::OtherRole),
        }
    }

    /// Whether `payload` is a user-role `message`.
    fn is_user_message(payload: &serde_json::Value) -> bool {
        payload.get("type").and_then(serde_json::Value::as_str) == Some("message")
            && payload.get("role").and_then(serde_json::Value::as_str) == Some("user")
    }

    /// Whether any text item of a message is an [`InjectedFragment`].
    fn has_injected_fragment(payload: &serde_json::Value) -> bool {
        Self::message_text_items(payload).any(|text| InjectedFragment::of(text).is_some())
    }

    /// The entries of a user message that holds at least one
    /// [`InjectedFragment`], item by item, or `None` for any other payload
    /// (which projects as usual).
    ///
    /// Codex itself drops the whole message from the history it shows when
    /// any item is a fragment (`codex-rs/core/src/event_mapping.rs`,
    /// `parse_user_message`), which is safe for Codex only because it never
    /// puts what the user typed into the same message: the injected context
    /// is assembled into a message of its own (`build_initial_context`). A
    /// converter cannot rely on every writer doing that, so an item that is
    /// not a fragment still becomes the message's `UserMessage` (items joined
    /// by newlines) and is never lost. Each fragment item projects as
    /// [`InjectedFragment`] documents.
    fn injected_user_message_entries(
        line_offset: u64,
        payload: &serde_json::Value,
    ) -> Option<Vec<SessionEntryType>> {
        if !Self::is_user_message(payload) || !Self::has_injected_fragment(payload) {
            return None;
        }
        let mut entries = Vec::new();
        let mut user_text: Option<usize> = None;
        for (index, text) in Self::message_text_items(payload).enumerate() {
            match InjectedFragment::of(text) {
                Some(fragment) => entries.extend(fragment.entries(line_offset, index, text)),
                None if text.trim().is_empty() => {}
                None => match user_text.and_then(|at| entries.get_mut(at)) {
                    Some(SessionEntryType::UserMessage { content }) => {
                        content.push('\n');
                        content.push_str(text);
                    }
                    _ => {
                        user_text = Some(entries.len());
                        entries.push(SessionEntryType::UserMessage {
                            content: text.to_string(),
                        });
                    }
                },
            }
        }
        Some(entries)
    }

    /// The text of each item of a message's `content` (a bare string counts
    /// as one item).
    fn message_text_items(payload: &serde_json::Value) -> impl Iterator<Item = &str> {
        let content = payload.get("content");
        let single = content.and_then(serde_json::Value::as_str);
        let items = content
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str));
        single.into_iter().chain(items)
    }

    /// The working directory an injected environment context names, for a
    /// user-role `message` payload that carries one.
    ///
    /// Codex rendered it two ways: `Current working directory: <path>` on a
    /// line of its own (openai/codex#2243, 2025-08-14) and, from
    /// openai/codex#2272 (2025-08-21), `<cwd><path></cwd>`. Neither escaped
    /// the path, so it is taken verbatim, trimmed.
    fn environment_context_cwd(payload: &serde_json::Value) -> Option<String> {
        if !Self::is_user_message(payload) {
            return None;
        }
        Self::message_text_items(payload)
            .filter(|text| InjectedFragment::of(text) == Some(InjectedFragment::EnvironmentContext))
            .find_map(|text| {
                let tagged = text
                    .split_once("<cwd>")
                    .and_then(|(_, rest)| rest.split_once("</cwd>").map(|(cwd, _)| cwd));
                let labelled = || {
                    text.lines()
                        .find_map(|line| line.trim().strip_prefix("Current working directory:"))
                };
                tagged
                    .or_else(labelled)
                    .map(str::trim)
                    .filter(|cwd| !cwd.is_empty())
                    .map(str::to_string)
            })
    }

    fn response_item_text_from_value(value: &serde_json::Value) -> Option<String> {
        match value {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(items) => {
                let text = items
                    .iter()
                    .filter_map(|item| {
                        item.get("text")
                            .or_else(|| item.get("thinking"))
                            .or_else(|| item.get("content"))
                            .and_then(|value| value.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty()).then_some(text)
            }
            _ => None,
        }
    }

    /// Convert a CodexRolloutItem into a SessionEntryType.
    ///
    /// Note: `LocalShellCall` is handled specially in `project_entry()` to emit
    /// both `ToolUse` and `ToolResult` events when output is present. This
    /// method is only used for `LocalShellCall` when called from contexts
    /// other than `project_entry()`.
    fn convert_entry_type(item: &CodexRolloutItem) -> SessionEntryType {
        match item {
            CodexRolloutItem::SessionMeta { payload } => SessionEntryType::SessionHeader {
                session_id: payload.meta.id.clone(),
                cwd: payload.meta.cwd.clone(),
                metadata: serde_json::json!({
                    "originator": payload.meta.originator,
                    "cli_version": payload.meta.cli_version,
                    "git": payload.git,
                }),
            },

            // `project_value` projects every `response_item` line before
            // this fallback, so this arm only keeps the match total.
            CodexRolloutItem::ResponseItem { payload } => serde_json::to_value(payload)
                .ok()
                .and_then(|payload| Self::response_item_entries(0, &payload).ok())
                .and_then(|entries| entries.into_iter().next())
                .unwrap_or_else(|| SessionEntryType::Unknown {
                    description: "Codex response_item without conversation content".into(),
                }),

            CodexRolloutItem::Message { payload } => Self::convert_message_entry(payload),

            CodexRolloutItem::LocalShellCall { payload } => SessionEntryType::ToolUse {
                tool_name: "Bash".to_string(),
                tool_id: Some(payload.call_id.clone()),
                args: serde_json::json!({
                    "command": payload.action.command,
                    "cwd": payload.action.cwd,
                    "status": payload.status,
                }),
            },

            CodexRolloutItem::FunctionCall { payload } => {
                // Parse the arguments JSON string
                let args: serde_json::Value =
                    crate::session_watchers::parse_embedded_json(&payload.arguments)
                        .unwrap_or_else(|| serde_json::json!({"raw": payload.arguments}));

                // TODO: Codex sub-agent detection. Codex sub-agents operate at the API
                // level — the CLI spawns parallel agents that make separate API calls.
                // The rollout JSONL does not have an explicit sub-agent marker. To detect
                // sub-agents, we would need to inspect the conversation structure (e.g.,
                // detecting fresh system prompts mid-conversation, or function_call entries
                // that spawn agents). For now, sub_agent_id remains None for Codex entries.

                SessionEntryType::ToolUse {
                    tool_name: payload.name.clone(),
                    tool_id: Some(payload.call_id.clone()),
                    args,
                }
            }

            CodexRolloutItem::FunctionCallOutput { payload } => SessionEntryType::ToolResult {
                tool_id: payload.call_id.clone(),
                content: payload.output.clone(),
                is_error: false,
            },

            CodexRolloutItem::EventMsg { payload } => SessionEntryType::Unknown {
                description: format!(
                    "Event: {} (level: {})",
                    payload
                        .message
                        .as_deref()
                        .or(payload.text.as_deref())
                        .or(payload.kind.as_deref())
                        .unwrap_or_default(),
                    payload.level.as_deref().unwrap_or("info")
                ),
            },
        }
    }

    /// Convert a CodexMessagePayload into a SessionEntryType.
    ///
    /// Handles both user and assistant messages, including content blocks
    /// with text, thinking, and tool_result types.
    fn convert_message_entry(payload: &CodexMessagePayload) -> SessionEntryType {
        // Extract text content from message blocks
        let (content, is_thinking) = Self::extract_message_content(&payload.content);

        if payload.role == "user" {
            SessionEntryType::UserMessage { content }
        } else {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            }
        }
    }

    /// Extract text content from Codex content blocks.
    ///
    /// Returns (content, is_thinking) tuple.
    fn extract_message_content(blocks: &[CodexContentBlock]) -> (String, bool) {
        let mut texts = Vec::new();
        let mut is_thinking = false;

        for block in blocks {
            match block {
                CodexContentBlock::Text { text } => {
                    texts.push(text.clone());
                }
                CodexContentBlock::Thinking { thinking } => {
                    texts.push(thinking.clone());
                    is_thinking = true;
                }
            }
        }

        (texts.join("\n"), is_thinking)
    }

    /// Send the header `parser` holds for its environment context, if any.
    /// Returns `false` when the receiver is gone.
    async fn send_held_header(
        parser: &mut CodexSessionEventParser,
        event_tx: &mpsc::Sender<SessionFileEvent>,
    ) -> bool {
        match parser.release_held_header() {
            Some(header) => event_tx.send(header).await.is_ok(),
            None => true,
        }
    }

    /// Watch the file and emit events on the channel.
    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        parse_failures: Arc<EntryParseFailures>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        mode: WatchMode,
    ) {
        let WatchMode {
            start,
            read_chunk_bytes,
            read_pause,
            tail_wake,
        } = mode;
        let mut parser = CodexSessionEventParser::new(0)
            .counting_skipped_lines_in(Arc::clone(&parse_failures), "CodexSessionWatcher");
        let mut buffer = vec![0u8; read_chunk_bytes];

        // Wait for file to exist
        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            match open_session_file_async(&session_path).await {
                Ok(f) => {
                    break f;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "CodexSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tail_wake.wait().await;
                }
                Err(e) => {
                    warn!(
                        "CodexSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        match start {
            WatchStart::Beginning => {}
            WatchStart::End => {
                if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                    offset.store(pos, Ordering::Relaxed);
                    parser.reset(pos);
                    debug!("CodexSessionWatcher: Starting from end at offset {}", pos);
                }
            }
            // Every byte before the offset is left unread; a failed seek ends
            // the watch rather than reading from anywhere else.
            WatchStart::Offset(start_offset) => {
                match file.seek(SeekFrom::Start(start_offset)).await {
                    Ok(pos) => {
                        offset.store(pos, Ordering::Relaxed);
                        parser.reset(pos);
                        debug!("CodexSessionWatcher: Starting at offset {}", pos);
                    }
                    Err(e) => {
                        warn!(
                            "CodexSessionWatcher: Error seeking to offset {} in {}: {}",
                            start_offset,
                            session_path.display(),
                            e
                        );
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                }
            }
        }

        // Main watch loop
        loop {
            // A stopping watcher releases the header it holds into the
            // channel before closing it, so a one-shot read of a complete
            // file (`read_complete_session_file`) still receives it.
            if !running.load(Ordering::Relaxed) {
                Self::send_held_header(&mut parser, &event_tx).await;
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                Self::send_held_header(&mut parser, &event_tx).await;
                return;
            }

            let current_offset = offset.load(Ordering::Relaxed);
            if current_offset > 0 && !read_pause.is_zero() {
                tokio::time::sleep(read_pause).await;
            }
            if let Err(e) = file.seek(SeekFrom::Start(current_offset)).await {
                warn!("CodexSessionWatcher: Error seeking: {}", e);
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    // Everything written so far is read: a header still held
                    // for its environment context would wait for input that
                    // may never come.
                    if !Self::send_held_header(&mut parser, &event_tx).await {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    match reopen_session_file_if_size_changed(&session_path, &file, current_offset)
                        .await
                    {
                        Ok(Some((reopened, resume_offset))) => {
                            file = reopened;
                            offset.store(resume_offset, Ordering::Relaxed);
                            parser.reset(resume_offset);
                            debug!(
                                "CodexSessionWatcher: Reopened changed session file at offset {}",
                                resume_offset
                            );
                            continue;
                        }
                        Ok(None) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => warn!(
                            "CodexSessionWatcher: Error checking session file at EOF: {} - {}",
                            session_path.display(),
                            error
                        ),
                    }
                    tail_wake.wait().await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    trace!(
                        "CodexSessionWatcher: Read {} bytes at offset {}",
                        bytes_read, current_offset
                    );

                    for parsed in parser.parse_new_content(data) {
                        match parsed {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                parse_failures.record("CodexSessionWatcher", e.offset(), &e);
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("CodexSessionWatcher: Error reading file: {}", e);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    // Check for file truncation
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("CodexSessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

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

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for CodexSessionWatcher {
    fn drop(&mut self) {
        if self.shutdown_tx.is_some() {
            self.tail_wake.interrupt();
        }
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for CodexSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Codex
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

        let session_path = self.session_path.clone();
        let running = self.running.clone();
        let offset = self.offset.clone();
        let parse_failures = self.parse_failures.clone();
        let read_pause = self.read_pause;
        let read_chunk_bytes = self.read_chunk_bytes;
        let tail_wake = self.tail_wake.clone();

        tokio::spawn(async move {
            Self::watch_loop(
                session_path,
                running,
                offset,
                parse_failures,
                event_tx,
                shutdown_rx,
                WatchMode {
                    start,
                    read_chunk_bytes,
                    read_pause,
                    tail_wake,
                },
            )
            .await;
        });

        debug!(
            "CodexSessionWatcher: Started watching {}",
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
            "CodexSessionWatcher: Stopped watching {}",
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

    /// A complete rollout is read [`COMPLETE_READ_CHUNK_BYTES`] at a time.
    /// Only the number of reads changes: the framing yields the same records
    /// whatever the read boundaries are.
    fn set_tail_wake(&mut self, wake: TailWake) {
        self.tail_wake = wake;
    }

    fn prepare_complete_read(&mut self) {
        self.read_chunk_bytes = COMPLETE_READ_CHUNK_BYTES;
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::Write as _;

    use super::*;
    use anyhow::{Context, Result};
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Duration, timeout};

    struct PersistentTestLog {
        path: PathBuf,
    }

    impl PersistentTestLog {
        fn new(name: &str) -> Result<Self> {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/codex-session-watcher");
            std::fs::create_dir_all(&directory).with_context(|| {
                format!("create persistent log directory {}", directory.display())
            })?;
            let path = directory.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                Uuid::new_v4()
            ));
            std::fs::write(&path, "Codex watcher regression log\n")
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
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({} bytes)", self.path.display(), size)
        }
    }

    /// Helper to create a Codex session_meta header.
    fn make_session_meta() -> String {
        r#"{"timestamp":"2025-01-15T12:00:00.000Z","type":"session_meta","payload":{"meta":{"id":"test-session-001","timestamp":"2025-01-15T12:00:00.000Z","cwd":"/workspace","originator":"codex-cli","cli_version":"0.1.0"},"git":{"branch":"main"}}}"#.to_string()
    }

    /// Helper to create a Codex message entry.
    fn make_message(role: &str, content: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:01.000Z","type":"message","payload":{{"role":"{}","content":[{{"type":"text","text":"{}"}}]}}}}"#,
            role, content
        )
    }

    /// Helper to create a Codex thinking message.
    fn make_thinking_message(content: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:01.000Z","type":"message","payload":{{"role":"assistant","content":[{{"type":"thinking","thinking":"{}"}}]}}}}"#,
            content
        )
    }

    /// Helper to create a Codex local_shell_call entry with output.
    fn make_shell_call(command: &str, output: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_abc123","status":"completed","action":{{"command":"{}","cwd":"/workspace"}},"output":"{}"}}}}"#,
            command, output
        )
    }

    /// Helper to create a Codex local_shell_call entry without output (in_progress status).
    fn make_shell_call_no_output(command: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_xyz789","status":"in_progress","action":{{"command":"{}","cwd":"/workspace"}}}}}}"#,
            command
        )
    }

    /// Helper to create a completed Codex local_shell_call entry without output.
    fn make_completed_shell_call_no_output(command: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_quiet123","status":"completed","action":{{"command":"{}","cwd":"/workspace"}}}}}}"#,
            command
        )
    }

    /// Helper to create a Codex local_shell_call entry with failed status.
    fn make_shell_call_failed(command: &str, error_output: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:02.000Z","type":"local_shell_call","payload":{{"call_id":"call_err456","status":"failed","action":{{"command":"{}","cwd":"/workspace"}},"output":"{}"}}}}"#,
            command, error_output
        )
    }

    /// Helper to create a Codex function_call entry.
    fn make_function_call(name: &str, args: &str) -> String {
        format!(
            r#"{{"timestamp":"2025-01-15T12:00:03.000Z","type":"function_call","payload":{{"name":"{}","arguments":"{}","call_id":"call_def456"}}}}"#,
            name,
            args.replace('"', r#"\""#)
        )
    }

    fn make_response_item_function_call(name: &str, args: &str) -> String {
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": name,
                "arguments": args,
                "call_id": "call_response_item"
            }
        })
        .to_string()
    }

    // ========================================================================
    // Basic Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn codex_native_task_complete_is_preserved_for_turn_tracking() {
        let log =
            std::env::temp_dir().join(format!("codex-task-complete-{}.log", uuid::Uuid::new_v4()));
        let mut parser = CodexSessionEventParser::new(0);
        let raw = b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n";
        let events = parser.parse_new_content(raw);
        std::fs::write(&log, format!("{events:?}")).unwrap();
        assert_eq!(events.len(), 1, "{}", log.display());
        let event = events[0].as_ref().unwrap();
        assert_eq!(
            event.len(),
            1,
            "task_complete must not be discarded: {}",
            log.display()
        );
        assert!(event[0].raw_json.as_deref().unwrap().contains("task_complete"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/test.rollout.jsonl");
        let watcher = CodexSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Codex);
        assert!(!watcher.is_running());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_session_meta() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_session_meta();

        let events = watcher.parse_entry(0, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "SessionMeta should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "test-session-001");
                assert_eq!(cwd, "/workspace");
                assert!(metadata.get("cli_version").is_some());
            }
            _ => panic!("Expected SessionHeader, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_current_flat_session_meta() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "session_meta",
            "payload": {
                "id": "019e0000-0000-7000-8000",
                "timestamp": "2026-05-07T02:15:00.000Z",
                "cwd": "/workspace",
                "originator": "codex-tui",
                "cli_version": "0.125.0"
            }
        })
        .to_string();

        let events = watcher.parse_entry(0, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "019e0000-0000-7000-8000");
                assert_eq!(cwd, "/workspace");
                assert_eq!(metadata["originator"], "codex-tui");
            }
            _ => panic!("Expected SessionHeader, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_current_non_evidence_records_are_skipped() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));

        for record_type in ["turn_context", "event_msg", "compacted"] {
            let json = serde_json::json!({
                "timestamp": "2026-05-07T02:15:00.000Z",
                "type": record_type,
                "payload": { "type": "task_started" }
            })
            .to_string();
            let events = watcher.parse_entry(0, &json).expect("Should parse");
            assert!(events.is_empty(), "{record_type} should not emit evidence");
        }
    }

    /// FSA2 round E (FSA1 class 10): the records this reader keeps as
    /// `Unknown` on purpose name their reason, so the import audit counts
    /// them as `ignored` and `unknown` stays "not recognised". A record that
    /// converts, one that projects to no event (which has its own
    /// `no_event_reason`) and one of a type the reader does not know name
    /// none.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_turn_rollback_and_error_markers_name_their_reason() {
        let reason = |line: &str| {
            CodexSessionWatcher::carried_reason(&serde_json::from_str(line).expect("JSON"))
                .map(IgnoredRecordReason::as_str)
        };
        let user = |text: &str| {
            serde_json::json!({"type": "response_item", "payload": {"type": "message",
                "role": "user", "content": [{"type": "input_text", "text": text}]}})
            .to_string()
        };
        assert_eq!(
            reason(
                r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"a"}}"#
            ),
            Some("turn-boundary")
        );
        assert_eq!(
            reason(r#"{"type":"event_msg","payload":{"type":"thread_rolled_back","num_turns":1}}"#),
            Some("rollback")
        );
        assert_eq!(
            reason(r#"{"type":"event_msg","payload":{"type":"error","message":"a"}}"#),
            Some("error-notice")
        );
        assert_eq!(
            reason(&user("<turn_aborted>\nstop\n</turn_aborted>")),
            Some("turn-boundary")
        );
        assert_eq!(reason(&user("a prompt")), None, "a prompt converts");
        assert_eq!(
            reason(r#"{"type":"turn_context","payload":{"cwd":"/w"}}"#),
            None,
            "no event: CodexNoEventReason names it"
        );
        assert_eq!(
            reason(r#"{"type":"arbitrary_runtime_record","payload":{"opaque":true}}"#),
            None,
            "a type the reader does not know stays unknown"
        );
    }

    /// Codex 0.153.3 writes token accounting after model responses. It must not
    /// interrupt projection of the following semantic record. A Codex record of
    /// a type the reader does not know is handed on as one `Unknown` event with
    /// its raw line, at its exact offset, never refused (FSA2 class 1: Codex
    /// keeps adding record types, and a refusal lost the record from the
    /// import); see `test_a_line_without_the_codex_envelope_is_still_refused`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_token_usage_record_is_nonsemantic_and_unknown_types_are_handed_on() -> Result<()> {
        const START_OFFSET: u64 = 317;
        const TOKEN_USAGE: &str = r#"{"timestamp":"2026-09-10T07:56:27.528Z","ordinal":12,"type":"token_usage_record","payload":{"thread_id":"01a08a51-432f-7aa2-8637-5e807d49c21d","turn_id":"01a08a51-593e-7c10-ad30-be3a31cb840b","session_id":"01a08a51-432f-7aa2-8637-5e807d49c21d","root_turn_id":"01a08a51-593e-7c10-ad30-be3a31cb840b","response_id":"resp_0e82489334da7e69016aa262a7469887d2988e1609278126b1","usage":{"input_tokens":17508,"cached_input_tokens":10880,"cache_write_input_tokens":0,"output_tokens":46,"reasoning_output_tokens":0,"total_tokens":17554},"turn_token_usage":{"input_tokens":17508,"cached_input_tokens":10880,"cache_write_input_tokens":0,"output_tokens":46,"reasoning_output_tokens":0,"total_tokens":17554},"thread_token_usage":{"input_tokens":17508,"cached_input_tokens":10880,"cache_write_input_tokens":0,"output_tokens":46,"reasoning_output_tokens":0,"total_tokens":17554}}}"#;
        const SEMANTIC: &str = r#"{"timestamp":"2026-09-10T07:56:35.176Z","ordinal":21,"type":"response_item","payload":{"type":"message","id":"msg_0e82489334da7e69016aa262b240a487d28852d34a09c17c77","role":"assistant","content":[{"type":"output_text","text":"I’ll run a harmless command that prints the current directory and system information."}],"phase":"commentary","internal_chat_message_metadata_passthrough":{"turn_id":"01a08a51-7f47-7632-bf5f-8feca1809f76","create_time":1789026992.756362,"content_item_kinds":["unknown"]}}}"#;
        const UNKNOWN: &str = r#"{"timestamp":"2026-09-10T07:56:35.177Z","ordinal":22,"type":"arbitrary_runtime_record","payload":{"opaque":true}}"#;

        let log = PersistentTestLog::new("token-usage-record-classification")?;
        let semantic_offset = START_OFFSET + TOKEN_USAGE.len() as u64 + 2;
        let unknown_offset = semantic_offset + SEMANTIC.len() as u64 + 1;
        let stream = format!("{TOKEN_USAGE}\r\n{SEMANTIC}\n{UNKNOWN}\r\n");
        let physical_end = START_OFFSET + stream.len() as u64;
        let mut parser = CodexSessionEventParser::new(START_OFFSET);
        let projected = parser.parse_new_content(stream.as_bytes());
        log.note(format!(
            "start_offset={START_OFFSET}\nsemantic_offset={semantic_offset}\n\
             unknown_offset={unknown_offset}\nphysical_end={physical_end}\n\
             token_usage={TOKEN_USAGE}\nsemantic={SEMANTIC}\nunknown={UNKNOWN}\n\
             projected={projected:#?}"
        ))?;

        anyhow::ensure!(
            projected.len() == 3,
            "expected one projection result per framed record; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(&projected[0], Ok(events) if events.is_empty()),
            "token_usage_record did not project to an empty successful batch; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                &projected[1],
                Ok(events) if matches!(
                    events.as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::AgentMessage { content, is_thinking: false },
                        file_offset,
                        raw_json: Some(raw_json),
                        ..
                    }] if content
                        == "I’ll run a harmless command that prints the current directory and system information."
                        && *file_offset == semantic_offset
                        && raw_json == SEMANTIC
                )
            ),
            "semantic record after token usage was not projected exactly; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                &projected[2],
                Ok(events) if matches!(
                    events.as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::Unknown { description },
                        file_offset,
                        raw_json: Some(raw_json),
                        ..
                    }] if description.contains("arbitrary_runtime_record")
                        && *file_offset == unknown_offset
                        && raw_json == UNKNOWN
                )
            ),
            "an unknown record type was not handed on at its exact offset; {}",
            log.hint()
        );
        anyhow::ensure!(
            parser.offset() == physical_end && !parser.has_partial_record(),
            "framing state did not consume the complete CRLF/LF stream; {}",
            log.hint()
        );

        log.note("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_user_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_message("user", "Hello, Codex!");

        let events = watcher.parse_entry(100, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "User message should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, Codex!");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_assistant_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_message("assistant", "I'll help you!");

        let events = watcher.parse_entry(100, &json).expect("Should parse");
        assert_eq!(
            events.len(),
            1,
            "Assistant message should produce one event"
        );
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "I'll help you!");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_thinking_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_thinking_message("Let me think...");

        let events = watcher.parse_entry(100, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "Thinking message should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "Let me think...");
                assert!(is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_shell_call_with_output_emits_both_events() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_shell_call("ls -la", "file1.txt\\nfile2.txt");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        // LocalShellCall with output should produce two events: ToolUse and ToolResult
        assert_eq!(
            events.len(),
            2,
            "LocalShellCall with output should produce two events"
        );

        // First event: ToolUse
        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_id, &Some("call_abc123".to_string()));
                assert_eq!(args.get("command").unwrap(), "ls -la");
            }
            _ => panic!(
                "Expected ToolUse as first event, got {:?}",
                events[0].entry_type
            ),
        }

        // Second event: ToolResult
        match &events[1].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_abc123");
                assert!(content.contains("file1.txt"));
                assert!(!is_error, "Status 'completed' should not be an error");
            }
            _ => panic!(
                "Expected ToolResult as second event, got {:?}",
                events[1].entry_type
            ),
        }
    }

    /// A `local_shell_call` yields its call and its result at one offset; the
    /// parser numbers them by their place in the record, so a consumer that
    /// de-duplicates by offset and place keeps both (FSA2 round C2).
    #[test]
    #[serial_test::parallel(env)]
    fn test_parser_numbers_the_events_of_one_record() {
        let mut parser = CodexSessionEventParser::new(0);
        let line = make_shell_call("ls", "files") + "\n";
        let projected = parser.parse_new_content(line.as_bytes());
        let events = match projected.as_slice() {
            [Ok(events)] => events,
            other => panic!("one projected record expected: {other:?}"),
        };
        let places: Vec<_> =
            events.iter().map(|event| (event.file_offset, event.record_part)).collect();
        assert_eq!(places, vec![(0, 0), (0, 1)], "{events:#?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_shell_call_without_output_emits_only_tool_use() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_shell_call_no_output("ls -la");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        // LocalShellCall without output should produce only one event: ToolUse
        assert_eq!(
            events.len(),
            1,
            "LocalShellCall without output should produce one event"
        );

        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_id, &Some("call_xyz789".to_string()));
                assert_eq!(args.get("command").unwrap(), "ls -la");
                assert_eq!(args.get("status").unwrap(), "in_progress");
            }
            _ => panic!("Expected ToolUse, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_completed_shell_call_without_output_emits_tool_result() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_completed_shell_call_no_output("python3 -c 'pass'");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        assert_eq!(
            events.len(),
            2,
            "completed LocalShellCall without output should close with ToolResult"
        );

        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(tool_id, &Some("call_quiet123".to_string()));
                assert_eq!(args.get("status").unwrap(), "completed");
            }
            _ => panic!(
                "Expected ToolUse as first event, got {:?}",
                events[0].entry_type
            ),
        }

        match &events[1].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_quiet123");
                assert!(
                    content.is_empty(),
                    "quiet completed calls should preserve empty output"
                );
                assert!(!is_error, "completed status should not be an error");
            }
            _ => panic!(
                "Expected ToolResult as second event, got {:?}",
                events[1].entry_type
            ),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_shell_call_failed_emits_error_tool_result() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_shell_call_failed("cat /nonexistent", "No such file or directory");

        let events = watcher.parse_entry(200, &json).expect("Should parse");

        // LocalShellCall with output (even failed) should produce two events
        assert_eq!(
            events.len(),
            2,
            "Failed LocalShellCall with output should produce two events"
        );

        // First event: ToolUse
        match &events[0].entry_type {
            SessionEntryType::ToolUse { tool_name, .. } => {
                assert_eq!(tool_name, "Bash");
            }
            _ => panic!("Expected ToolUse as first event"),
        }

        // Second event: ToolResult with is_error = true
        match &events[1].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_err456");
                assert!(content.contains("No such file or directory"));
                assert!(*is_error, "Failed status should produce is_error = true");
            }
            _ => panic!(
                "Expected ToolResult as second event, got {:?}",
                events[1].entry_type
            ),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_function_call() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_function_call("Read", r#"{"path": "test.txt"}"#);

        let events = watcher.parse_entry(300, &json).expect("Should parse");
        assert_eq!(events.len(), 1, "FunctionCall should produce one event");
        let event = &events[0];

        match &event.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Read");
                assert_eq!(tool_id, &Some("call_def456".to_string()));
                assert!(args.get("path").is_some());
            }
            _ => panic!("Expected ToolUse, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_response_item_user_message() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "Create a validation module" }
                ]
            }
        })
        .to_string();

        let events = watcher.parse_entry(400, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Create a validation module");
            }
            _ => panic!("Expected UserMessage, got {:?}", events[0].entry_type),
        }
    }

    /// Current Codex writes synthesized instruction, environment, and world
    /// state records around the real user prompt. Only the semantic
    /// user/assistant pair belongs in an AHR.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_current_response_item_semantic_sequence() -> Result<()> {
        let log = PersistentTestLog::new("current-response-item-semantic-sequence")?;
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let records = [
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "developer",
                    "content": [
                        { "type": "input_text", "text": "<permissions instructions>synthetic</permissions instructions>" },
                        { "type": "input_text", "text": "<skills_instructions>synthetic</skills_instructions>" }
                    ]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.001Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": "<environment_context>\n  <cwd>/isolated/workspace</cwd>\n  <shell>zsh</shell>\n  <current_date>2026-08-16</current_date>\n</environment_context>"
                    }]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.002Z",
                "type": "world_state",
                "payload": {
                    "turn_id": "turn-019e",
                    "cwd": "/isolated/workspace",
                    "approval_policy": "never",
                    "sandbox_policy": { "type": "danger-full-access" }
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.003Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "What is 2+2?" }]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.004Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "The answer is 4." }]
                }
            }),
        ];

        let parsed_result = records
            .iter()
            .enumerate()
            .map(|(index, record)| watcher.parse_entry(index as u64, &record.to_string()))
            .collect::<SessionWatcherResult<Vec<_>>>();
        log.note(format!(
            "records={records:#?}\nparsed_result={parsed_result:#?}"
        ))?;
        let parsed = parsed_result.with_context(|| {
            format!("parse current Codex response-item sequence; {}", log.hint())
        })?;

        anyhow::ensure!(
            parsed[0].is_empty() && parsed[1].is_empty() && parsed[2].is_empty(),
            "synthetic Codex instructions/context/state became AHR evidence; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                parsed[3].as_slice(),
                [SessionFileEvent {
                    entry_type: SessionEntryType::UserMessage { content },
                    ..
                }] if content == "What is 2+2?"
            ),
            "real Codex user message was not preserved; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                parsed[4].as_slice(),
                [SessionFileEvent {
                    entry_type: SessionEntryType::AgentMessage { content, is_thinking },
                    ..
                }] if content == "The answer is 4." && !is_thinking
            ),
            "real Codex assistant message was not preserved; {}",
            log.hint()
        );

        let envelope_variants = [
            "<environment_context></environment_context>",
            "  <ENVIRONMENT_CONTEXT><cwd>C:\\\\work</cwd></ENVIRONMENT_CONTEXT>\r\n",
            "\t<environment_context>\r\n<cwd>/tmp</cwd>\r\n</environment_context>  ",
        ];
        for (index, content) in envelope_variants.iter().enumerate() {
            let record = serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.004Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": content }]
                }
            });
            let events = watcher.parse_entry(10 + index as u64, &record.to_string())?;
            log.note(format!("envelope_variant={content:?}\nevents={events:#?}"))?;
            anyhow::ensure!(
                events.is_empty(),
                "complete Codex environment envelope variant became AHR evidence; {}",
                log.hint()
            );
        }

        let ordinary_mentions = [
            "Please explain <environment_context> in this prompt.",
            "<environment_context>this is deliberately incomplete",
            "</environment_context>",
            "<environment_context><cwd>/tmp</cwd>",
            "prefix <environment_context>x</environment_context>",
            "<environment_context>x</environment_context> suffix",
        ];
        for (index, content) in ordinary_mentions.iter().enumerate() {
            let record = serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.005Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": content }]
                }
            });
            let events = watcher.parse_entry(20 + index as u64, &record.to_string())?;
            log.note(format!("ordinary_mention={content:?}\nevents={events:#?}"))?;
            anyhow::ensure!(
                matches!(
                    events.as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::UserMessage { content: parsed },
                        ..
                    }] if parsed == content
                ),
                "ordinary environment-context mention was suppressed; {}",
                log.hint()
            );
        }
        log.note("result=ok")?;
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_response_item_function_call() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_response_item_function_call(
            "exec_command",
            r#"{"cmd":"sed -n '1,80p' src/config.rs"}"#,
        );

        let events = watcher.parse_entry(500, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "exec_command");
                assert_eq!(tool_id, &Some("call_response_item".to_string()));
                assert_eq!(
                    args.get("cmd").and_then(|value| value.as_str()),
                    Some("sed -n '1,80p' src/config.rs")
                );
            }
            _ => panic!("Expected ToolUse, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_response_item_function_call_output() {
        let watcher = CodexSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_response_item",
                "output": "config contents"
            }
        })
        .to_string();

        let events = watcher.parse_entry(600, &json).expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_response_item");
                assert_eq!(content, "config contents");
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult, got {:?}", events[0].entry_type),
        }
    }

    /// A synthetic rollout in the pre-`session_meta` format Codex wrote from
    /// May to September 2025 (FSA2m class M1): an untyped `SessionMeta`
    /// header, `record_type: "state"` snapshots, and bare `ResponseItem`
    /// lines with no `timestamp`/`type`/`payload` envelope. See
    /// `docs/research/Codex-Session-File-Format.md` § "Legacy rollouts".
    const LEGACY_ROLLOUT_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/legacy-pre-session-meta.jsonl");

    /// Every line of a legacy rollout projects; the header supplies the
    /// session id and start time, the injected environment context supplies
    /// its cwd, the injected user instructions are not a user prompt, bare
    /// items convert like their `response_item` counterparts, and state
    /// snapshots produce nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_legacy_pre_session_meta_rollout() -> Result<()> {
        let log = PersistentTestLog::new("legacy-pre-session-meta")?;
        let mut parser = CodexSessionEventParser::new(0);
        let projected = parser.parse_new_content(LEGACY_ROLLOUT_FIXTURE.as_bytes());
        log.note(format!("{projected:#?}"))?;
        let lines: Vec<&str> =
            LEGACY_ROLLOUT_FIXTURE.lines().filter(|line| !line.trim().is_empty()).collect();
        assert_eq!(
            projected.len(),
            lines.len(),
            "one result per record; {}",
            log.hint()
        );

        let mut per_line = Vec::new();
        for (index, result) in projected.into_iter().enumerate() {
            match result {
                Ok(events) => per_line.push(events),
                Err(error) => panic!("line {} was refused: {error}; {}", index + 1, log.hint()),
            }
        }

        // The header line names no cwd, so the parser holds it until the
        // environment context (line 4) and releases it with that line.
        assert!(
            per_line[0].is_empty(),
            "a header without a cwd is held for the environment context; {}",
            log.hint()
        );
        let [header] = per_line[3].as_slice() else {
            panic!(
                "the environment context releases the header, alone; {}",
                log.hint()
            );
        };
        match &header.entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "0b0e2f8e-1111-4111-8111-00000000c0de");
                assert_eq!(
                    cwd,
                    "/workspace/project",
                    "the cwd comes from <environment_context>; {}",
                    log.hint()
                );
                assert_eq!(metadata["git"]["branch"], "main", "{}", log.hint());
                assert_eq!(metadata["timestamp"], "2025-07-01T10:00:00.000Z");
            }
            other => panic!("expected SessionHeader, got {other:?}; {}", log.hint()),
        }
        assert_eq!(header.file_offset, 0, "the header keeps its own offset");
        assert_eq!(header.raw_json.as_deref(), Some(lines[0]), "{}", log.hint());
        assert_eq!(
            header.detected_at.to_rfc3339(),
            "2025-07-01T10:00:00+00:00",
            "the header's timestamp is the session's start; {}",
            log.hint()
        );
        assert!(parser.release_held_header().is_none(), "{}", log.hint());
        // Only `state` snapshots are known; another untyped record is refused,
        // never silently dropped.
        assert!(
            CodexSessionWatcher::project_entry(0, r#"{"record_type":"checkpoint"}"#).is_err(),
            "unknown record_type must be refused; {}",
            log.hint()
        );

        // `record_type: "state"` snapshots carry no conversation.
        for state_line in [1, 5, 15] {
            assert!(
                per_line[state_line].is_empty(),
                "state line {} produced events; {}",
                state_line + 1,
                log.hint()
            );
        }
        // Injected `<user_instructions>` are prompt scaffolding, as Codex's
        // own resume treated them, not something the user typed.
        assert!(
            per_line[2].is_empty(),
            "user instructions became a user prompt; {}",
            log.hint()
        );
        // A reasoning item with only `encrypted_content` has no readable text.
        assert!(per_line[9].is_empty(), "{}", log.hint());

        let single = |index: usize| -> &SessionEntryType {
            let [event] = per_line[index].as_slice() else {
                panic!("line {} projects to one event; {}", index + 1, log.hint());
            };
            assert!(event.raw_json.is_some(), "raw record kept; {}", log.hint());
            &event.entry_type
        };
        assert_eq!(
            single(4),
            &SessionEntryType::UserMessage {
                content: "List the files.".into()
            }
        );
        assert_eq!(
            single(6),
            &SessionEntryType::AgentMessage {
                content: "Listing the directory.".into(),
                is_thinking: true,
            }
        );
        assert_eq!(
            single(7),
            &SessionEntryType::ToolUse {
                tool_name: "shell".into(),
                tool_id: Some("call_0001".into()),
                args: serde_json::json!({"command": ["ls"]}),
            }
        );
        assert_eq!(
            single(8),
            &SessionEntryType::ToolResult {
                tool_id: "call_0001".into(),
                content: r#"{"output":"a.txt\n","metadata":{"exit_code":0}}"#.into(),
                is_error: false,
            }
        );
        // `local_shell_call`'s command is an argv array and its directory is
        // `working_directory`; the result arrives as a `function_call_output`.
        assert_eq!(
            single(10),
            &SessionEntryType::ToolUse {
                tool_name: "Bash".into(),
                tool_id: Some("call_0002".into()),
                args: serde_json::json!({
                    "command": "cat 'a b.txt'",
                    "cwd": "/workspace",
                    "status": "completed",
                }),
            }
        );
        assert_eq!(
            single(11),
            &SessionEntryType::ToolResult {
                tool_id: "call_0002".into(),
                content: "hello".into(),
                is_error: false,
            }
        );
        // Freeform tool calls (`custom_tool_call`, August 2025) are projected
        // by the same code as their `response_item` form, whatever that is;
        // here it only matters that they are not refused or dropped.
        single(12);
        single(13);
        assert_eq!(
            single(14),
            &SessionEntryType::AgentMessage {
                content: "The directory holds a.txt.".into(),
                is_thinking: false,
            }
        );
        Ok(())
    }

    // ========================================================================
    // FSA2 round B: Codex record shapes the fleet audit found (classes 1, 6
    // and 7 of FSA1's "Failure classes"). Every fixture is synthetic, written
    // from the record shapes in Codex's source at the named release tags; see
    // docs/research/Codex-Session-File-Format.md § "Records that convert to
    // no event".
    // ========================================================================

    /// Class 1: inter-agent metadata, in the Codex 0.156–0.162 shape (with
    /// `ordinal`) and the 0.144–0.153 shape (without), each before the
    /// `response_item/agent_message` that carries the inter-agent message.
    const INTER_AGENT_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/inter-agent-communication.jsonl");
    /// Class 6, Codex 0.128.0–0.137.0: plain `response_item` user messages,
    /// `event_msg/user_message` with `images`, `local_images`, `text_elements`.
    const USER_PROMPT_0_137_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-prompt-0.137.jsonl");
    /// Class 6, Codex 0.142.3–0.144.1: the user message gains
    /// `internal_chat_message_metadata_passthrough`; a prompt with an image.
    const USER_PROMPT_0_144_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-prompt-0.144.jsonl");
    /// Class 6, Codex 0.153.3: the user message gains `id`, the event gains
    /// `local_audio`; an image-only prompt, whose event has an empty message.
    const USER_PROMPT_0_153_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-prompt-0.153.jsonl");
    /// Class 7: a Codex `0.0.0` rollout's `<environment_context>` message and
    /// an empty user message, then a real prompt; and the 0.159.2 shape with
    /// the top-level `metadata` object, both an environment update and a
    /// prompt.
    const USER_CONTEXT_AND_EMPTY_FIXTURE: &str =
        include_str!("../../tests/fixtures/codex/user-message-context-and-empty.jsonl");

    /// Project `fixture` through the production parser, failing on any
    /// refused record, and return each line's events.
    fn project_fixture(
        log: &PersistentTestLog,
        fixture: &str,
    ) -> Result<Vec<Vec<SessionFileEvent>>> {
        let mut parser = CodexSessionEventParser::new(0);
        let projected = parser.parse_new_content(fixture.as_bytes());
        log.note(format!("{projected:#?}"))?;
        let lines = fixture.lines().filter(|line| !line.trim().is_empty()).count();
        anyhow::ensure!(
            projected.len() == lines,
            "one result per record; {}",
            log.hint()
        );
        projected
            .into_iter()
            .enumerate()
            .map(|(index, result)| {
                result.map_err(|error| {
                    anyhow::anyhow!("line {} was refused: {error}; {}", index + 1, log.hint())
                })
            })
            .collect()
    }

    /// The [`CodexNoEventReason`] of each line of `fixture`.
    fn no_event_reasons(fixture: &str) -> Result<Vec<Option<CodexNoEventReason>>> {
        fixture
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let record: serde_json::Value =
                    serde_json::from_str(line).context("fixture line is JSON")?;
                Ok(CodexSessionWatcher::no_event_reason(&record))
            })
            .collect()
    }

    /// A line without the Codex `type` + `payload` envelope is not a Codex
    /// record of an unknown type; it is not what the parser expects and is
    /// still refused (Native-Session-Migration.md R2), as are known types
    /// that do not deserialize.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_line_without_the_codex_envelope_is_still_refused() {
        for line in [
            r#"{"type":"user","message":{"role":"user","content":"hello"}}"#,
            r#"{"type":"function_call","payload":{"name":5}}"#,
            r#"{"id":5}"#,
        ] {
            assert!(
                CodexSessionWatcher::project_entry(0, line).is_err(),
                "{line} was not refused"
            );
            let record: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                CodexSessionWatcher::no_event_reason(&record),
                None,
                "{line}"
            );
        }
    }

    /// The `UserMessage` contents of `per_line`, in file order.
    fn user_messages(per_line: &[Vec<SessionFileEvent>]) -> Vec<String> {
        per_line
            .iter()
            .flatten()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::UserMessage { content } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    /// Class 1: Codex 0.144.1–0.162.1 write `inter_agent_communication_metadata`
    /// before each inter-agent message. It was the fleet's only record-level
    /// parse failure: the record fell through to `CodexRolloutLine`, which has
    /// no such variant. It must read, as no event (it carries one boolean and
    /// no conversation), and the records around it must still convert.
    #[test]
    #[serial_test::parallel(env)]
    fn class1_inter_agent_communication_metadata_is_read() -> Result<()> {
        let log = PersistentTestLog::new("class1-inter-agent-metadata")?;
        let per_line = project_fixture(&log, INTER_AGENT_FIXTURE)?;
        let reasons = no_event_reasons(INTER_AGENT_FIXTURE)?;
        log.note(format!("reasons={reasons:?}"))?;
        for metadata_line in [2, 4] {
            anyhow::ensure!(
                per_line[metadata_line].is_empty(),
                "line {} (metadata) produced events; {}",
                metadata_line + 1,
                log.hint()
            );
            anyhow::ensure!(
                reasons[metadata_line] == Some(CodexNoEventReason::InterAgentMetadata),
                "line {} is skipped as inter-agent metadata; {}",
                metadata_line + 1,
                log.hint()
            );
        }
        anyhow::ensure!(
            user_messages(&per_line) == ["Ask the child agent to list the files."],
            "the prompt converts; {}",
            log.hint()
        );
        // The inter-agent messages themselves convert (FSA2m class M10), as
        // assistant messages that name their sender and recipient.
        for (message_line, sender) in [
            (3, "Message from /root to /root/child:\n"),
            (5, "Message from /root/child to /root:\n"),
        ] {
            anyhow::ensure!(
                matches!(
                    per_line[message_line].as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::AgentMessage { content, is_thinking: false },
                        raw_json: Some(_),
                        ..
                    }] if content.starts_with(sender)
                ),
                "line {} converts as an inter-agent message; {}",
                message_line + 1,
                log.hint()
            );
        }
        anyhow::ensure!(
            matches!(
                per_line[6].as_slice(),
                [SessionFileEvent { entry_type: SessionEntryType::AgentMessage { content, is_thinking: false }, .. }]
                    if content == "The child found a.txt."
            ),
            "the answer after the metadata converts; {}",
            log.hint()
        );
        Ok(())
    }

    /// Class 6: in every Codex version the fleet holds, a prompt is persisted
    /// twice: first as a `response_item` user message (the model history,
    /// what Codex replays on resume), then as `event_msg/user_message` (the
    /// UI copy, `record_user_prompt_and_emit_turn_item` in
    /// `codex-rs/core/src/session/mod.rs` at rust-v0.128.0 through
    /// rust-v0.153.3). Each prompt must yield exactly one `UserMessage`, from
    /// the response item; converting the event too would duplicate it.
    #[test]
    #[serial_test::parallel(env)]
    fn class6_each_prompt_converts_once_in_every_version_shape() -> Result<()> {
        for (shape, fixture, prompts, skipped) in [
            (
                "0.137",
                USER_PROMPT_0_137_FIXTURE,
                &["List the files.", "Show a.txt."][..],
                &[
                    (4, CodexNoEventReason::UserMessageEvent),
                    (6, CodexNoEventReason::UiEvent),
                    (8, CodexNoEventReason::UserMessageEvent),
                ][..],
            ),
            (
                "0.144",
                USER_PROMPT_0_144_FIXTURE,
                &["List the files.", "Describe this image."][..],
                &[
                    (3, CodexNoEventReason::UserMessageEvent),
                    (6, CodexNoEventReason::UserMessageEvent),
                ][..],
            ),
            (
                "0.153",
                USER_PROMPT_0_153_FIXTURE,
                &["List the files."][..],
                // The image-only prompt has no text: neither its response
                // item nor its event converts.
                &[
                    (2, CodexNoEventReason::UserMessageEvent),
                    (4, CodexNoEventReason::EmptyContent),
                    (5, CodexNoEventReason::EmptyContent),
                ][..],
            ),
        ] {
            let log = PersistentTestLog::new(&format!("class6-user-prompt-{shape}"))?;
            let per_line = project_fixture(&log, fixture)?;
            let reasons = no_event_reasons(fixture)?;
            log.note(format!("reasons={reasons:?}"))?;
            anyhow::ensure!(
                user_messages(&per_line) == prompts,
                "{shape}: each prompt converts exactly once; {}",
                log.hint()
            );
            for &(line, reason) in skipped {
                anyhow::ensure!(
                    per_line[line].is_empty() && reasons[line] == Some(reason),
                    "{shape}: line {} is not skipped as {reason:?}; {}",
                    line + 1,
                    log.hint()
                );
            }
        }
        Ok(())
    }

    /// Class 7: a `response_item` user message that yields no event is
    /// Codex's own `<environment_context>` block or a message without text,
    /// never a prompt. Both cases, in the Codex 0.0.0 shape and the 0.159.2
    /// shape with the top-level `metadata` object, next to real prompts of
    /// the same shapes, which convert.
    #[test]
    #[serial_test::parallel(env)]
    fn class7_only_context_and_empty_user_messages_yield_no_event() -> Result<()> {
        let log = PersistentTestLog::new("class7-context-and-empty")?;
        let per_line = project_fixture(&log, USER_CONTEXT_AND_EMPTY_FIXTURE)?;
        let reasons = no_event_reasons(USER_CONTEXT_AND_EMPTY_FIXTURE)?;
        log.note(format!("reasons={reasons:?}"))?;
        for (skipped, reason) in [
            (1, CodexNoEventReason::EnvironmentContext),
            (2, CodexNoEventReason::EmptyContent),
            (4, CodexNoEventReason::EnvironmentContext),
        ] {
            anyhow::ensure!(
                per_line[skipped].is_empty() && reasons[skipped] == Some(reason),
                "line {} is not skipped as {reason:?}; {}",
                skipped + 1,
                log.hint()
            );
        }
        anyhow::ensure!(
            user_messages(&per_line) == ["List the files.", "Now list the subdirectory."],
            "both prompts convert; {}",
            log.hint()
        );
        Ok(())
    }

    /// The initial context current Codex writes as one user message of two
    /// items, `AGENTS.md` instructions then the environment context, yields
    /// no event and is reported as `injected-context`, as are instructions
    /// alone; environment contexts alone stay `environment-context`. The
    /// audit's reason comes from the same projection as the events, so the
    /// two cannot disagree.
    #[test]
    #[serial_test::parallel(env)]
    fn injected_context_messages_report_their_no_event_reason() -> Result<()> {
        let log = PersistentTestLog::new("injected-context-reason")?;
        let message = |items: &[&str]| {
            serde_json::json!({
                "timestamp": "2026-10-01T10:00:00.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": items
                        .iter()
                        .map(|text| serde_json::json!({"type": "input_text", "text": text}))
                        .collect::<Vec<_>>(),
                },
            })
        };
        let instructions = "# AGENTS.md instructions\n\n<INSTRUCTIONS>\nBe brief.\n</INSTRUCTIONS>";
        let environment = "<environment_context>\n  <cwd>/workspace</cwd>\n</environment_context>";
        for (items, reason) in [
            (
                &[instructions, environment][..],
                CodexNoEventReason::InjectedContext,
            ),
            (&[instructions][..], CodexNoEventReason::InjectedContext),
            (
                &[environment, environment][..],
                CodexNoEventReason::EnvironmentContext,
            ),
        ] {
            let record = message(items);
            let events = CodexSessionWatcher::project_entry(0, &record.to_string())?;
            log.note(format!("items={items:?} events={events:?}"))?;
            anyhow::ensure!(
                events.is_empty(),
                "{items:?} produced events; {}",
                log.hint()
            );
            anyhow::ensure!(
                CodexSessionWatcher::no_event_reason(&record) == Some(reason),
                "{items:?} is not reported as {reason:?}; {}",
                log.hint()
            );
        }
        Ok(())
    }

    /// Codex builds of mid-August 2025 rendered the environment context as
    /// labelled lines (`Current working directory: <path>`) before
    /// openai/codex#2272 switched to `<cwd>` tags; the cwd is read from both.
    #[test]
    #[serial_test::parallel(env)]
    fn test_legacy_labelled_environment_context_names_the_cwd() -> Result<()> {
        let log = PersistentTestLog::new("legacy-labelled-environment-context")?;
        let fixture =
            include_str!("../../tests/fixtures/codex/legacy-environment-context-labelled.jsonl");
        let mut parser = CodexSessionEventParser::new(0);
        let projected = parser.parse_new_content(fixture.as_bytes());
        log.note(format!("{projected:#?}"))?;
        let events: Vec<SessionFileEvent> = projected
            .into_iter()
            .collect::<SessionWatcherResult<Vec<_>>>()
            .with_context(|| format!("labelled fixture refused; {}", log.hint()))?
            .into_iter()
            .flatten()
            .collect();
        let kinds: Vec<&SessionEntryType> = events.iter().map(|event| &event.entry_type).collect();
        anyhow::ensure!(
            matches!(
                kinds.as_slice(),
                [
                    SessionEntryType::SessionHeader { cwd, .. },
                    SessionEntryType::UserMessage { content: prompt },
                    SessionEntryType::AgentMessage { .. },
                ] if cwd == "/workspace/labelled" && prompt == "Say hi."
            ),
            "events {kinds:?}; {}",
            log.hint()
        );
        Ok(())
    }

    /// The held-header rule's edges: a rollout whose conversation starts
    /// before any environment context releases the header (without a cwd)
    /// ahead of it, and one that ends while the header is held releases it at
    /// the end of input, whether or not its last line is terminated. A
    /// `session_meta` that names its cwd is never held, and one that does
    /// not takes it from the environment context, like a legacy header.
    #[test]
    #[serial_test::parallel(env)]
    fn test_header_without_cwd_is_held_only_until_conversation_or_end() -> Result<()> {
        let log = PersistentTestLog::new("held-header-edges")?;
        let header = r#"{"id":"0b0e2f8e-3333-4333-8333-00000000c0de","timestamp":"2025-07-01T10:00:00.000Z","instructions":null}"#;
        let state = r#"{"record_type":"state"}"#;
        let prompt =
            r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"Go."}]}"#;
        let environment = r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context><cwd>/late</cwd></environment_context>"}]}"#;
        let is_header = |event: &SessionFileEvent, expected_cwd: &str| {
            matches!(&event.entry_type,
                SessionEntryType::SessionHeader { cwd, .. } if cwd == expected_cwd)
        };

        // Conversation first: the header goes out ahead of it, without a cwd,
        // and a later environment context does not emit a second header.
        let mut parser = CodexSessionEventParser::new(0);
        let results = parser
            .parse_new_content(format!("{header}\n{state}\n{prompt}\n{environment}\n").as_bytes());
        log.note(format!("conversation-first={results:#?}"))?;
        let batches = results.into_iter().collect::<SessionWatcherResult<Vec<_>>>()?;
        anyhow::ensure!(
            batches[0].is_empty()
                && batches[1].is_empty()
                && batches[2].len() == 2
                && is_header(&batches[2][0], "")
                && matches!(
                    batches[2][1].entry_type,
                    SessionEntryType::UserMessage { .. }
                )
                && batches[3].is_empty(),
            "conversation-first rollout; {}",
            log.hint()
        );
        anyhow::ensure!(parser.release_held_header().is_none(), "{}", log.hint());

        // Header and state only, terminated: `finish` releases the header.
        let mut parser = CodexSessionEventParser::new(0);
        let results = parser.parse_new_content(format!("{header}\n{state}\n").as_bytes());
        anyhow::ensure!(
            results.iter().all(|result| matches!(result, Ok(events) if events.is_empty())),
            "header-only rollout emitted early: {results:?}; {}",
            log.hint()
        );
        let finished = parser.finish().transpose()?.unwrap_or_default();
        log.note(format!("header-only finish={finished:#?}"))?;
        anyhow::ensure!(
            matches!(finished.as_slice(), [event] if is_header(event, "")),
            "finish did not release the held header; {}",
            log.hint()
        );
        anyhow::ensure!(parser.finish().is_none(), "released twice; {}", log.hint());

        // Unterminated environment context as the last line: `finish` fills
        // the held header from it.
        let mut parser = CodexSessionEventParser::new(0);
        let results = parser.parse_new_content(format!("{header}\n{environment}").as_bytes());
        anyhow::ensure!(results.len() == 1, "{results:?}; {}", log.hint());
        let finished = parser.finish().transpose()?.unwrap_or_default();
        anyhow::ensure!(
            matches!(finished.as_slice(), [event] if is_header(event, "/late")),
            "unterminated environment context: {finished:?}; {}",
            log.hint()
        );

        // A current `session_meta` with a cwd projects at once, and the
        // environment context leaves it alone.
        let meta = make_session_meta();
        let mut parser = CodexSessionEventParser::new(0);
        let results = parser.parse_new_content(format!("{meta}\n{environment}\n").as_bytes());
        let batches = results.into_iter().collect::<SessionWatcherResult<Vec<_>>>()?;
        anyhow::ensure!(
            matches!(batches[0].as_slice(), [event] if is_header(event, "/workspace"))
                && batches[1].is_empty(),
            "session_meta with a cwd: {batches:?}; {}",
            log.hint()
        );

        // A `session_meta` without a cwd is held and filled, uniformly.
        let meta = r#"{"timestamp":"2025-10-01T00:00:00.000Z","type":"session_meta","payload":{"id":"s-1","cwd":"","originator":"codex_cli_rs","cli_version":"0.40.0"}}"#;
        let mut parser = CodexSessionEventParser::new(0);
        let results = parser.parse_new_content(format!("{meta}\n{environment}\n").as_bytes());
        let batches = results.into_iter().collect::<SessionWatcherResult<Vec<_>>>()?;
        log.note(format!("session_meta without cwd={batches:#?}"))?;
        anyhow::ensure!(
            batches[0].is_empty()
                && matches!(batches[1].as_slice(), [event] if is_header(event, "/late")),
            "session_meta without a cwd was not filled; {}",
            log.hint()
        );
        log.note("result=ok")?;
        Ok(())
    }

    /// Codex's injected user instructions are not user prompts in any
    /// format: `<user_instructions>` (until 0.53), the later
    /// `# AGENTS.md instructions for <dir>` … `</INSTRUCTIONS>` fragment,
    /// including Codex 0.118+'s single message that carries it and the
    /// environment context as two items, the 0.160 form without the
    /// directory, and a `<skill>` payload. A prompt that only mentions the
    /// markers stays a prompt, and an environment context that is one item of
    /// such a message still names the cwd.
    #[test]
    #[serial_test::parallel(env)]
    fn test_injected_user_instructions_are_not_user_prompts() -> Result<()> {
        let log = PersistentTestLog::new("injected-user-instructions")?;
        let current = |items: serde_json::Value| {
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.000Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "user", "content": items }
            })
            .to_string()
        };
        let text = |text: &str| serde_json::json!({ "type": "input_text", "text": text });
        let agents_md = "# AGENTS.md instructions for /workspace\n\n<INSTRUCTIONS>\nAlways run the tests.\n</INSTRUCTIONS>";
        let scaffolding = [
            current(serde_json::json!([text("<user_instructions>\n\nBe terse.\n\n</user_instructions>")])),
            current(serde_json::json!([text(agents_md)])),
            current(serde_json::json!([
                text(agents_md),
                text("<environment_context>\n  <cwd>/workspace</cwd>\n</environment_context>")
            ])),
            r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"  <USER_INSTRUCTIONS>x</USER_INSTRUCTIONS>\n"}]}"#.to_string(),
            current(serde_json::json!([
                text("# AGENTS.md instructions\n\n<INSTRUCTIONS>\nAlways run the tests.\n</INSTRUCTIONS>"),
                text("<environment_context>\n  <shell>zsh</shell>\n</environment_context>")
            ])),
            current(serde_json::json!([text(
                "<skill>\n<name>demo</name>\n<path>/skills/demo/SKILL.md</path>\nDo the demo.\n</skill>"
            )])),
        ];
        for (index, record) in scaffolding.iter().enumerate() {
            let projected = CodexSessionWatcher::project_record(index as u64, record)?;
            log.note(format!("scaffolding={record}\nprojected={projected:#?}"))?;
            anyhow::ensure!(
                projected.events.is_empty(),
                "injected instructions became AHR evidence; {}",
                log.hint()
            );
            if index == 2 {
                anyhow::ensure!(
                    projected.environment_cwd.as_deref() == Some("/workspace"),
                    "the two-item message's environment context names no cwd; {}",
                    log.hint()
                );
            }
        }

        let prompts = [
            "Please follow <user_instructions> here.",
            "<user_instructions>never closed",
            "# AGENTS.md instructions for /workspace, please summarize them",
            "Explain </INSTRUCTIONS>",
            "<skill>never closed",
            "</turn_aborted>",
        ];
        for (index, prompt) in prompts.iter().enumerate() {
            let record = current(serde_json::json!([text(prompt)]));
            let events = CodexSessionWatcher::project_entry(100 + index as u64, &record)?;
            log.note(format!("prompt={prompt:?}\nevents={events:#?}"))?;
            anyhow::ensure!(
                matches!(
                    events.as_slice(),
                    [SessionFileEvent {
                        entry_type: SessionEntryType::UserMessage { content },
                        ..
                    }] if content == prompt
                ),
                "an ordinary prompt was suppressed; {}",
                log.hint()
            );
        }
        log.note("result=ok")?;
        Ok(())
    }

    /// The fragments that record what happened in a session are not user
    /// prompts either, and are not dropped: a `<user_shell_command>` is the
    /// tool execution the user started, a `<subagent_notification>` is the
    /// sub-agent's message with its report (an unreadable one is carried
    /// raw), and `<turn_aborted>` is carried as an `Unknown` event with its
    /// raw record. And a message that mixes a fragment with text the user
    /// typed (Codex never writes one, another writer might) keeps that text
    /// as its prompt.
    #[test]
    #[serial_test::parallel(env)]
    fn test_injected_session_activity_is_not_a_user_prompt() -> Result<()> {
        let log = PersistentTestLog::new("injected-session-activity")?;
        let current = |items: serde_json::Value| {
            serde_json::json!({
                "timestamp": "2026-08-16T03:39:17.000Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "user", "content": items }
            })
            .to_string()
        };
        let text = |text: &str| serde_json::json!({ "type": "input_text", "text": text });
        let project = |offset: u64, record: &str| -> Result<Vec<SessionFileEvent>> {
            let events = CodexSessionWatcher::project_entry(offset, record)?;
            log.note(format!("record={record}\nevents={events:#?}"))?;
            anyhow::ensure!(
                events.iter().all(|event| event.raw_json.as_deref() == Some(record)),
                "every event keeps its raw record; {}",
                log.hint()
            );
            Ok(events)
        };
        let kinds = |events: &[SessionFileEvent]| -> Vec<SessionEntryType> {
            events.iter().map(|event| event.entry_type.clone()).collect()
        };

        // `!ls -a` that failed, then one that succeeded.
        let shell = |code: i32| {
            format!(
                "<user_shell_command>\n<command>\nls -a\n</command>\n<result>\nExit code: {code}\n\
                 Duration: 0.0100 seconds\nOutput:\nx </result> y\n</result>\n</user_shell_command>"
            )
        };
        for (offset, code) in [(7_u64, 1), (8, 0)] {
            let record = current(serde_json::json!([text(&shell(code))]));
            let events = project(offset, &record)?;
            let tool_id = format!("user-shell-command-{offset}-0");
            anyhow::ensure!(
                kinds(&events)
                    == vec![
                        SessionEntryType::ToolUse {
                            tool_name: "Bash".into(),
                            tool_id: Some(tool_id.clone()),
                            args: serde_json::json!({ "command": "ls -a", "initiator": "user" }),
                        },
                        SessionEntryType::ToolResult {
                            tool_id,
                            content: format!(
                                "Exit code: {code}\nDuration: 0.0100 seconds\nOutput:\nx </result> y"
                            ),
                            is_error: code != 0,
                        },
                    ],
                "user shell command (exit {code}); {}",
                log.hint()
            );
        }
        let broken = current(serde_json::json!([text(
            "<user_shell_command>\nls\n</user_shell_command>"
        )]));
        anyhow::ensure!(
            matches!(kinds(&project(9, &broken)?).as_slice(),
                [SessionEntryType::Unknown { description }] if description.contains("user_shell_command")),
            "an unreadable user shell command is carried, not dropped; {}",
            log.hint()
        );

        let fragment = |marker: &str, body: &str| {
            current(serde_json::json!([text(&format!(
                "<{marker}>\n{body}\n</{marker}>"
            ))]))
        };
        let record = fragment(
            "turn_aborted",
            "The user interrupted the previous turn on purpose.",
        );
        anyhow::ensure!(
            matches!(kinds(&project(10, &record)?).as_slice(),
                [SessionEntryType::Unknown { description }]
                    if description == "Codex turn_aborted"),
            "turn_aborted is carried raw, not a prompt; {}",
            log.hint()
        );

        // A sub-agent's final status is a message from that agent, carrying
        // its report, in every `AgentStatus` form Codex writes: the
        // `agent_path` key of 0.117 onwards and the `agent_id` of 0.105-0.116.
        for (body, expected) in [
            (
                r#"{"agent_path":"/root/worker","status":{"completed":"Done.\nAll green."}}"#,
                "Sub-agent /root/worker completed:\nDone.\nAll green.",
            ),
            (
                r#"{"agent_path":"/root/worker","status":{"completed":null}}"#,
                "Sub-agent /root/worker completed.",
            ),
            (
                r#"{"agent_path":"/root/worker","status":{"errored":"stream failed"}}"#,
                "Sub-agent /root/worker errored:\nstream failed",
            ),
            (
                r#"{"agent_path":"/root/worker","status":"shutdown"}"#,
                "Sub-agent /root/worker shut down.",
            ),
            (
                r#"{"agent_path":"/root/worker","status":"not_found"}"#,
                "Sub-agent /root/worker not found.",
            ),
            (
                r#"{"agent_id":"0199aaaa-0000-7000-8000-000000000001","status":{"completed":"Done."}}"#,
                "Sub-agent 0199aaaa-0000-7000-8000-000000000001 completed:\nDone.",
            ),
        ] {
            let record = fragment("subagent_notification", body);
            anyhow::ensure!(
                kinds(&project(10, &record)?)
                    == vec![SessionEntryType::AgentMessage {
                        content: expected.to_string(),
                        is_thinking: false,
                    }],
                "subagent_notification {body} converts to the sub-agent's message; {}",
                log.hint()
            );
        }
        // A notification this reader cannot read is carried raw, never
        // dropped and never a prompt.
        for body in [
            "not json",
            r#"{"status":{"completed":"Done."}}"#,
            r#"{"agent_path":"/root/worker"}"#,
            r#"{"agent_path":"/root/worker","status":{"a_future_status":1}}"#,
        ] {
            let record = fragment("subagent_notification", body);
            anyhow::ensure!(
                matches!(kinds(&project(10, &record)?).as_slice(),
                    [SessionEntryType::Unknown { description }]
                        if description.starts_with("Codex subagent_notification")),
                "an unreadable subagent_notification {body:?} is carried raw; {}",
                log.hint()
            );
        }

        // Typed text beside injected items is the prompt, in item order.
        let mixed = current(serde_json::json!([
            text("Part one."),
            text("<environment_context>\n  <cwd>/mixed</cwd>\n</environment_context>"),
            text("# AGENTS.md instructions for /mixed\n\n<INSTRUCTIONS>\nx\n</INSTRUCTIONS>"),
            text("Part two."),
            text("<turn_aborted>\nstop\n</turn_aborted>"),
        ]));
        let projected = CodexSessionWatcher::project_record(11, &mixed)?;
        log.note(format!("mixed projected={projected:#?}"))?;
        anyhow::ensure!(
            matches!(kinds(&projected.events).as_slice(), [
                SessionEntryType::UserMessage { content },
                SessionEntryType::Unknown { .. },
            ] if content == "Part one.\nPart two.")
                && projected.environment_cwd.as_deref() == Some("/mixed"),
            "typed text beside injected items was lost; {}",
            log.hint()
        );
        log.note("result=ok")?;
        Ok(())
    }

    /// A one-shot read of a complete legacy rollout gets the header with its
    /// cwd, and one with no conversation still gets its header: the watcher
    /// releases a held header when it stops.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_one_shot_read_releases_the_legacy_header() -> Result<()> {
        let log = PersistentTestLog::new("one-shot-legacy-header")?;
        let temp = TempDir::new()?;
        let full = temp.path().join("rollout-full.jsonl");
        std::fs::write(&full, LEGACY_ROLLOUT_FIXTURE)?;
        let mut watcher = CodexSessionWatcher::new(full);
        let events = crate::session_watchers::read_complete_session_file(&mut watcher).await?;
        log.note(format!("full={events:#?}"))?;
        anyhow::ensure!(
            matches!(&events.first().map(|event| &event.entry_type),
                Some(SessionEntryType::SessionHeader { cwd, .. }) if cwd == "/workspace/project"),
            "the first event is the header with its cwd; {}",
            log.hint()
        );

        let bare = temp.path().join("rollout-bare.jsonl");
        std::fs::write(
            &bare,
            "{\"id\":\"0b0e2f8e-4444-4444-8444-00000000c0de\",\"timestamp\":\"2025-07-01T10:00:00.000Z\"}\n{\"record_type\":\"state\"}\n",
        )?;
        let mut watcher = CodexSessionWatcher::new(bare);
        let events = crate::session_watchers::read_complete_session_file(&mut watcher).await?;
        log.note(format!("bare={events:#?}"))?;
        anyhow::ensure!(
            matches!(events.as_slice(), [SessionFileEvent {
                entry_type: SessionEntryType::SessionHeader { cwd, .. }, ..
            }] if cwd.is_empty()),
            "a header-only rollout lost its header; {}",
            log.hint()
        );
        log.note("result=ok")?;
        Ok(())
    }

    /// The public byte-stream parser is the one framing/classification path for
    /// live and completed rollouts. Pin transport details that a line-oriented
    /// test reader can otherwise silently implement differently.
    #[test]
    #[serial_test::parallel(env)]
    fn test_event_parser_preserves_stream_and_projection_contract() -> Result<()> {
        fn append_record(bytes: &mut Vec<u8>, record: &str, terminator: &[u8]) -> u64 {
            let offset = bytes.len() as u64;
            bytes.extend_from_slice(b" \t");
            bytes.extend_from_slice(record.as_bytes());
            bytes.extend_from_slice(b"  ");
            bytes.extend_from_slice(terminator);
            offset
        }

        let log = PersistentTestLog::new("event-parser-stream-projection-contract")?;
        let developer = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "developer",
                "content": [{ "type": "input_text", "text": "generated instructions" }]
            }
        })
        .to_string();
        let system = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.010Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "system",
                "content": [{ "type": "input_text", "text": "generated system control" }]
            }
        })
        .to_string();
        let environment = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.020Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "<environment_context>\r\n<cwd>/work</cwd>\r\n</environment_context>"
                }]
            }
        })
        .to_string();
        let world_state = serde_json::json!({
            "timestamp": "2026-08-17T08:00:00.030Z",
            "type": "world_state",
            "payload": { "turn_id": "turn-stream", "cwd": "/work" }
        })
        .to_string();
        let user = serde_json::json!({
            "timestamp": "2026-08-17T08:00:01.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Inspect café.rs exactly" }]
            }
        })
        .to_string();
        let malformed = r#"{"timestamp":"broken""#;
        let legacy_shell = make_shell_call_failed("cat missing", "missing file");
        let response_call =
            make_response_item_function_call("exec_command", r#"{"cmd":"sed -n '1,20p' café.rs"}"#);
        let final_assistant = serde_json::json!({
            "timestamp": "2026-08-17T08:00:04.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Inspection complete." }]
            }
        })
        .to_string();

        let mut bytes = b"\r\n".to_vec();
        let developer_offset = append_record(&mut bytes, &developer, b"\r\n");
        let system_offset = append_record(&mut bytes, &system, b"\n");
        let environment_offset = append_record(&mut bytes, &environment, b"\r\n");
        let world_state_offset = append_record(&mut bytes, &world_state, b"\n");
        let user_offset = append_record(&mut bytes, &user, b"\r\n");
        let malformed_offset = append_record(&mut bytes, malformed, b"\n");
        let legacy_offset = append_record(&mut bytes, &legacy_shell, b"\r\n");
        let response_call_offset = append_record(&mut bytes, &response_call, b"\n");
        let final_offset = append_record(&mut bytes, &final_assistant, b"");
        let physical_len = bytes.len() as u64;

        let mut parser = CodexSessionEventParser::new(0);
        let mut projected = Vec::new();
        for chunk in bytes.chunks(17) {
            projected.extend(parser.parse_new_content(chunk));
        }
        log.note(format!(
            "offsets={{developer:{developer_offset}, system:{system_offset}, \
             environment:{environment_offset}, world_state:{world_state_offset}, \
             user:{user_offset}, malformed:{malformed_offset}, legacy:{legacy_offset}, \
             response_call:{response_call_offset}, final:{final_offset}}}\n\
             physical_len={physical_len}\nprojected={projected:#?}"
        ))?;

        anyhow::ensure!(
            parser.offset() == physical_len && parser.has_partial_record(),
            "unterminated final record was not buffered at the physical EOF; {}",
            log.hint()
        );

        let mut events = Vec::new();
        let mut error_offsets = Vec::new();
        for result in projected {
            match result {
                Ok(batch) => events.extend(batch),
                Err(SessionWatcherError::JsonParse { offset, .. }) => error_offsets.push(offset),
                Err(error) => anyhow::bail!("unexpected projection error: {error}; {}", log.hint()),
            }
        }
        anyhow::ensure!(
            error_offsets == [malformed_offset],
            "malformed-record recovery lost its exact byte offset: {error_offsets:?}; {}",
            log.hint()
        );

        let final_batch = parser
            .finish()
            .transpose()
            .with_context(|| format!("finish unterminated final record; {}", log.hint()))?
            .context("expected one unterminated final record")?;
        events.extend(final_batch);
        log.note(format!("events={events:#?}"))?;

        anyhow::ensure!(
            parser.offset() == physical_len && !parser.has_partial_record(),
            "finish leaked its synthetic delimiter into parser state; {}",
            log.hint()
        );
        anyhow::ensure!(
            events.iter().map(|event| event.file_offset).collect::<Vec<_>>()
                == [
                    user_offset,
                    legacy_offset,
                    legacy_offset,
                    response_call_offset,
                    final_offset,
                ],
            "semantic event offsets drifted from physical JSONL line starts; {}",
            log.hint()
        );
        anyhow::ensure!(
            events.iter().map(|event| event.raw_json.as_deref()).collect::<Vec<_>>()
                == [
                    Some(user.as_str()),
                    Some(legacy_shell.as_str()),
                    Some(legacy_shell.as_str()),
                    Some(response_call.as_str()),
                    Some(final_assistant.as_str()),
                ],
            "raw_json did not use the live framer's CRLF/outer-whitespace normalization; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[0].entry_type,
                SessionEntryType::UserMessage { ref content }
                    if content == "Inspect café.rs exactly"
            ),
            "genuine user content was not preserved exactly; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[1].entry_type,
                SessionEntryType::ToolUse {
                    ref tool_name,
                    tool_id: Some(ref tool_id),
                    ..
                } if tool_name == "Bash" && tool_id == "call_err456"
            ) && matches!(
                events[2].entry_type,
                SessionEntryType::ToolResult {
                    ref tool_id,
                    ref content,
                    is_error: true,
                } if tool_id == "call_err456" && content == "missing file"
            ),
            "legacy terminal shell call did not retain its two-event identity; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[3].entry_type,
                SessionEntryType::ToolUse {
                    ref tool_name,
                    tool_id: Some(ref tool_id),
                    ..
                } if tool_name == "exec_command" && tool_id == "call_response_item"
            ),
            "current response-item tool identity changed; {}",
            log.hint()
        );
        anyhow::ensure!(
            matches!(
                events[4].entry_type,
                SessionEntryType::AgentMessage {
                    ref content,
                    is_thinking: false,
                } if content == "Inspection complete."
            ),
            "unterminated final assistant record was not projected; {}",
            log.hint()
        );
        log.note("result=ok")?;
        Ok(())
    }

    // ========================================================================
    // Integration Tests
    // ========================================================================

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_detects_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.rollout.jsonl");

        // Create initial file with header
        let header = make_session_meta();
        fs::write(&session_path, format!("{}\n", header))
            .await
            .expect("Failed to write");

        let mut watcher = CodexSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Should receive header
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::SessionHeader { .. }
        ));

        // Append message
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let message = make_message("assistant", "Hello!");
        file.write_all(format!("{}\n", message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should receive message
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_batched_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.rollout.jsonl");

        fs::write(&session_path, "").await.expect("Failed to create");

        let mut watcher = CodexSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Write multiple entries at once
        // Note: make_shell_call produces 2 events (ToolUse + ToolResult), so 5 entries = 6 events
        let entries = [
            make_session_meta(),                     // 1 event
            make_message("user", "Message 1"),       // 1 event
            make_message("assistant", "Response 1"), // 1 event
            make_shell_call("ls", "files"),          // 2 events (ToolUse + ToolResult)
            make_message("assistant", "Done!"),      // 1 event
        ];

        let content = entries.join("\n") + "\n";
        fs::write(&session_path, content).await.expect("Failed to write");

        // Should receive all events (5 entries but 6 events due to shell call with output)
        let expected_events = 6;
        let mut received = 0;
        while received < expected_events {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(_)) => received += 1,
                Ok(None) => panic!("Channel closed after {} events", received),
                Err(_) => panic!("Timeout after {} events", received),
            }
        }

        assert_eq!(received, expected_events);
        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.rollout.jsonl");

        // Create file with existing entries
        let entries = [make_session_meta(), make_message("user", "Old message")];
        fs::write(&session_path, entries.join("\n") + "\n")
            .await
            .expect("Failed to write");

        let mut watcher = CodexSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(true).await.expect("Failed to start");

        // Give watcher time to seek
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Append new entry
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let new_message = make_message("assistant", "New response");
        file.write_all(format!("{}\n", new_message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should only receive the new entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::AgentMessage { content, .. } => {
                assert_eq!(content, "New response");
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    /// Write a synthetic Codex 0.157 rollout of the shape that timed out in
    /// the FSA2m audit: tens of thousands of ordinary records around a few
    /// `event_msg/item_completed` records of a `CommandExecution` whose
    /// captured output makes each one a megabyte or more. Every string is
    /// generated; nothing comes from a real session. Returns the file's
    /// bytes, as the watcher would read them back.
    fn write_rollout_with_huge_item_completed_records(
        path: &std::path::Path,
        ordinary_groups: usize,
        huge_records: usize,
        huge_output_bytes: usize,
    ) -> Result<Vec<u8>> {
        use serde_json::json;
        let mut bytes = Vec::new();
        let mut push = |record: serde_json::Value| -> Result<()> {
            serde_json::to_writer(&mut bytes, &record)?;
            bytes.push(b'\n');
            Ok(())
        };
        push(json!({
            "timestamp": "2026-09-01T00:00:00.000Z",
            "type": "session_meta",
            "payload": {
                "id": "01a0e525-0000-7000-8000-000000000001",
                "timestamp": "2026-09-01T00:00:00.000Z",
                "cwd": "/workspace/synthetic",
                "originator": "codex_cli_rs",
                "cli_version": "0.157.1"
            }
        }))?;
        // A filler output with a multi-byte character, so that read boundaries
        // also fall inside code points.
        let huge_output = "synthetic output line é\n".repeat(huge_output_bytes / 25 + 1);
        let huge_every = (ordinary_groups / huge_records.max(1)).max(1);
        for group in 0..ordinary_groups {
            let call_id = format!("call_{group}");
            push(json!({
                "timestamp": "2026-09-01T00:00:01.000Z",
                "type": "response_item",
                "payload": {"type": "reasoning", "summary": [{"type": "summary_text", "text": "Synthetic plan."}]}
            }))?;
            push(json!({
                "timestamp": "2026-09-01T00:00:02.000Z",
                "type": "response_item",
                "payload": {"type": "custom_tool_call", "call_id": call_id, "name": "apply_patch", "input": "synthetic patch"}
            }))?;
            push(json!({
                "timestamp": "2026-09-01T00:00:03.000Z",
                "type": "response_item",
                "payload": {"type": "custom_tool_call_output", "call_id": call_id, "output": "synthetic result"}
            }))?;
            push(json!({
                "timestamp": "2026-09-01T00:00:04.000Z",
                "type": "event_msg",
                "payload": {"type": "token_count", "info": null, "rate_limits": null}
            }))?;
            let output = if group % huge_every == 0 && group / huge_every < huge_records {
                huge_output.as_str()
            } else {
                "ok\n"
            };
            push(json!({
                "timestamp": "2026-09-01T00:00:05.000Z",
                "ordinal": group,
                "type": "event_msg",
                "payload": {
                    "type": "item_completed",
                    "thread_id": "thread-synthetic",
                    "turn_id": "turn-synthetic",
                    "started_at_ms": 0,
                    "completed_at_ms": 1,
                    "item": {
                        "type": "CommandExecution",
                        "id": format!("item_{group}"),
                        "command": ["bash", "-lc", "synthetic"],
                        "cwd": "/workspace/synthetic",
                        "status": "completed",
                        "exit_code": 0,
                        "aggregated_output": output,
                        "formatted_output": output,
                        "stdout": output,
                        "stderr": ""
                    }
                }
            }))?;
        }
        std::fs::write(path, &bytes)
            .with_context(|| format!("write synthetic rollout {}", path.display()))?;
        Ok(bytes)
    }

    /// What a comparison of two reads of one rollout looks at in an event:
    /// where its record starts, which part of the record it is, and what it
    /// projects to.
    type EventShape = (u64, u32, String);

    /// The [`EventShape`] of `event`.
    fn event_shape(event: &SessionFileEvent) -> EventShape {
        (
            event.file_offset,
            event.record_part,
            format!("{:?}", event.entry_type),
        )
    }

    /// [`event_shape`] of every event of every record a parser yielded, with
    /// a record that failed to parse kept as its error.
    fn summarize_parse_results(
        results: &[SessionWatcherResult<Vec<SessionFileEvent>>],
    ) -> Vec<Result<Vec<EventShape>, String>> {
        results
            .iter()
            .map(|result| match result {
                Ok(events) => Ok(events.iter().map(event_shape).collect()),
                Err(error) => Err(error.to_string()),
            })
            .collect()
    }

    /// FSA2m: the one Codex rollout the audit timed out on (467 MB, Codex
    /// 0.157.1) holds `item_completed` records of up to 2.4 MB. The watcher
    /// reads [`READ_CHUNK_BYTES`] at a time, and the JSONL framing searched
    /// the whole buffered partial record for its newline again on every
    /// read, so one record of `L` bytes cost `L² / (2 × 8 KiB)` bytes of
    /// scanning: 6.4 GB for that file, 13.7 times its size. The framing's
    /// work must be bounded by the bytes it is given, whatever the records'
    /// sizes; the chunked parse must also still equal a whole-buffer parse.
    #[test]
    #[serial_test::parallel(env)]
    fn huge_records_read_in_chunks_are_framed_in_linear_time() -> Result<()> {
        let log = PersistentTestLog::new("huge-records-linear-framing")?;
        let dir = TempDir::new()?;
        let path = dir.path().join("rollout-synthetic.jsonl");
        let bytes = write_rollout_with_huge_item_completed_records(&path, 2_000, 4, 1 << 20)?;
        // Read back from the file, as the watcher does.
        let read_back = std::fs::read(&path)?;
        anyhow::ensure!(
            read_back == bytes,
            "rollout read back differs; {}",
            log.hint()
        );

        let mut chunked = CodexSessionEventParser::new(0);
        let mut chunked_results = Vec::new();
        for chunk in read_back.chunks(READ_CHUNK_BYTES) {
            chunked_results.extend(chunked.parse_new_content(chunk));
        }
        let mut whole = CodexSessionEventParser::new(0);
        let whole_results = whole.parse_new_content(&read_back);

        let scanned = chunked.jsonl.newline_scan_bytes();
        let input = read_back.len() as u64;
        log.note(format!(
            "input_bytes={input} newline_scan_bytes={scanned} ratio={:.2} \
             records={} chunk={READ_CHUNK_BYTES}",
            scanned as f64 / input as f64,
            chunked_results.len()
        ))?;
        anyhow::ensure!(
            scanned <= 2 * input,
            "framing scanned {scanned} bytes for {input} bytes of input (more than twice); {}",
            log.hint()
        );
        anyhow::ensure!(
            chunked.offset() == input && !chunked.has_partial_record(),
            "chunked parse did not consume the whole rollout; {}",
            log.hint()
        );
        anyhow::ensure!(
            chunked_results.len() == 1 + 5 * 2_000
                && summarize_parse_results(&chunked_results)
                    == summarize_parse_results(&whole_results),
            "chunked and whole-buffer parses differ ({} vs {} records); {}",
            chunked_results.len(),
            whole_results.len(),
            log.hint()
        );
        Ok(())
    }

    /// FSA2m: a rollout declared complete is read
    /// [`COMPLETE_READ_CHUNK_BYTES`] at a time, a live one
    /// [`READ_CHUNK_BYTES`] at a time, and the larger reads change nothing
    /// but their number. The one-shot read of a rollout with records larger
    /// than a read (so that read boundaries fall inside records and inside
    /// multi-byte characters) yields the same events as the live framing fed
    /// 8 KiB at a time.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_complete_rollout_is_read_in_large_chunks_with_the_same_events() -> Result<()> {
        let log = PersistentTestLog::new("complete-read-large-chunks")?;
        let dir = TempDir::new()?;
        let path = dir.path().join("rollout-synthetic.jsonl");
        let bytes = write_rollout_with_huge_item_completed_records(&path, 300, 3, 1 << 20)?;
        anyhow::ensure!(
            bytes.len() > 4 * COMPLETE_READ_CHUNK_BYTES,
            "the rollout must span several complete-file reads; {}",
            log.hint()
        );

        let mut watcher = CodexSessionWatcher::new(path.clone());
        anyhow::ensure!(
            watcher.read_chunk_bytes == READ_CHUNK_BYTES,
            "a live watcher reads {} bytes at a time; {}",
            watcher.read_chunk_bytes,
            log.hint()
        );
        let events = timeout(
            Duration::from_secs(120),
            crate::session_watchers::read_complete_session_file(&mut watcher),
        )
        .await
        .context("one-shot read timed out")??;
        anyhow::ensure!(
            watcher.read_chunk_bytes == COMPLETE_READ_CHUNK_BYTES,
            "a complete read reads {} bytes at a time; {}",
            watcher.read_chunk_bytes,
            log.hint()
        );

        let mut live = CodexSessionEventParser::new(0);
        let mut expected = Vec::new();
        for chunk in bytes.chunks(READ_CHUNK_BYTES) {
            for parsed in live.parse_new_content(chunk) {
                expected.extend(parsed.map_err(|error| anyhow::anyhow!("{error}"))?);
            }
        }
        expected.extend(live.release_held_header());

        let actual: Vec<_> = events.iter().map(event_shape).collect();
        let expected: Vec<_> = expected.iter().map(event_shape).collect();
        log.note(format!(
            "input_bytes={} events={} expected={}",
            bytes.len(),
            actual.len(),
            expected.len()
        ))?;
        anyhow::ensure!(
            !actual.is_empty() && actual == expected,
            "the complete read yielded {} events, the 8 KiB framing {}; {}",
            actual.len(),
            expected.len(),
            log.hint()
        );
        anyhow::ensure!(
            watcher.current_offset() == bytes.len() as u64,
            "the complete read stopped at {} of {} bytes; {}",
            watcher.current_offset(),
            bytes.len(),
            log.hint()
        );
        Ok(())
    }
}

#[cfg(test)]
mod embedded_json_cost_tests {
    use super::*;

    /// A `<subagent_notification>` whose JSON body is too costly to parse
    /// stands for no notification (SEC-681), and a small one still does.
    /// The dense pad (30 MB of `0,`) would parse into 15 million values,
    /// about 480 MB, before the agent and status are read.
    #[test]
    #[serial_test::parallel(env)]
    fn a_costly_subagent_notification_body_is_not_parsed() {
        let notification = |pad: &str| {
            format!(
                "<subagent_notification>{{\"agent_path\":\"worker\",\"status\":\"running\"{pad}}}</subagent_notification>"
            )
        };
        let dense = format!(",\"pad\":[{}0]", "0,".repeat(15_000_000));
        assert_eq!(
            InjectedFragment::subagent_notification(&notification(&dense)),
            None,
            "the costly body was parsed"
        );
        assert_eq!(
            InjectedFragment::subagent_notification(&notification("")).as_deref(),
            Some("Sub-agent worker running.")
        );
    }

    /// A tool call whose `arguments` string holds a JSON document too
    /// costly to parse keeps the text, unparsed (SEC-681). The line's own
    /// cost check counts a string as its length, so the document inside it
    /// is checked where it is parsed: these 30 MB of `0,` would parse into
    /// 15 million values, about 480 MB. A small document still parses.
    #[test]
    #[serial_test::parallel(env)]
    fn costly_tool_call_arguments_are_kept_as_text() {
        let dense = format!("[{}0]", "0,".repeat(15_000_000));
        let payload = serde_json::json!({
            "type": "function_call",
            "name": "shell",
            "arguments": dense,
            "call_id": "call-1",
        });
        let Ok(entries) = CodexSessionWatcher::response_item_entries(0, &payload) else {
            panic!("the costly call gave no entry");
        };
        let Some(SessionEntryType::ToolUse { args, .. }) = entries.first() else {
            panic!("the costly call gave no tool use");
        };
        assert_eq!(
            args.get("raw").and_then(serde_json::Value::as_str).map(str::len),
            Some(dense.len()),
            "the costly arguments were parsed rather than kept as text"
        );

        let small = serde_json::json!({
            "type": "function_call",
            "name": "shell",
            "arguments": "{\"cmd\":\"ls\"}",
            "call_id": "call-2",
        });
        let Ok(entries) = CodexSessionWatcher::response_item_entries(0, &small) else {
            panic!("the small call gave no entry");
        };
        assert!(
            matches!(entries.first(), Some(SessionEntryType::ToolUse { args, .. }) if args["cmd"] == "ls"),
            "the small arguments were not parsed"
        );
    }
}
