// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex session writer implementation.
//!
//! This module provides [`CodexSessionWriter`] that generates session files
//! in the JSONL "rollout" format used by Codex CLI. The format features a
//! session_meta header on the first line followed by rollout items.
//!
//! # Rollout File Structure
//!
//! Codex finds a thread by its UUID under `$CODEX_HOME/sessions`, in files
//! named after it:
//! ```text
//! $CODEX_HOME/sessions/YYYY/MM/DD/rollout-YYYY-MM-DDThh-mm-ss-<uuid>.jsonl
//! ```
//! [`ah_core::agent_paths::codex_rollout_relative_path`] builds that path;
//! the forker writes a fork there and resumes it with `codex resume <uuid>`.
//!
//! # Entry Types the writer emits
//!
//! These are the shapes `codex` 0.162 itself persists and reads back on
//! resume; lines of any other shape are skipped by `codex` without an error:
//!
//! - **session_meta**: First line. The thread fields (`id`, `timestamp`,
//!   `cwd`, `originator`, `cli_version`, `source`) sit directly under
//!   `payload`, next to the optional `git` state. `id` is the thread UUID
//!   `codex resume` takes.
//! - **response_item**: The model-visible history: `message` (user
//!   `input_text`, assistant `output_text`), `function_call` and the
//!   `function_call_output` that answers it.
//! - **event_msg**: What `codex` shows for the thread (`user_message`,
//!   `agent_message`, `agent_reasoning`) and lists it by.
//!
//! Reasoning is written only as an `agent_reasoning` event: a `reasoning`
//! response item is sent back to the model on the next turn, and one without
//! the encrypted content the API issued cannot be.
//!
//! The legacy item shapes ([`CodexRolloutItem::Message`],
//! [`CodexRolloutItem::LocalShellCall`], ...) are still parsed, for rollouts
//! written by older tools, but are never written.
//!
//! # References
//!
//! - Codex CLI source: https://github.com/openai/codex
//! - Rollout format based on reverse engineering of Codex CLI session files
//!
//! # `cli_version`
//!
//! The `session_meta` header records the Codex CLI version, and there is no
//! placeholder (`specs/Native-Session-Migration.md` R5):
//!
//! - converters ([`CodexSessionWriter::new`]) stamp the version they were
//!   given: the installed `codex --version` ([`super::installed_version`]) or
//!   an explicit `--target-version`;
//! - the time-travel forker ([`CodexSessionWriter::for_forks`]) stamps the
//!   `cli_version` recorded in the session it forks
//!   ([`SessionMetadata::agent_version`]), else the version of the Codex the
//!   fork launches, and refuses to write when neither is known.

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

/// MIME type for JSONL files.
const JSONL_MIME_TYPE: &str = "application/x-jsonlines";

/// File extension for Codex rollout session files.
const FILE_EXTENSION: &str = "rollout.jsonl";

/// Default originator identifier for Codex CLI sessions.
const DEFAULT_ORIGINATOR: &str = "codex-cli";

/// The `source` a written thread records. `codex resume`'s picker lists
/// interactive sources (`cli`, `vscode`) by default; resuming by ID finds the
/// thread whatever it records.
const DEFAULT_SOURCE: &str = "cli";

/// The thread UUID a rollout written for `session_id` is stored under:
/// `session_id` itself when it is a UUID (a Codex session being forked),
/// else a fresh one, because `codex resume` takes only a UUID or a thread
/// name.
fn thread_id_for(session_id: &str) -> String {
    match Uuid::parse_str(session_id.trim()) {
        Ok(uuid) => uuid.hyphenated().to_string(),
        Err(_) => Uuid::now_v7().hyphenated().to_string(),
    }
}

// ============================================================================
// Data Structures for Codex Rollout Format
// ============================================================================

/// Root structure for each line in a Codex rollout file.
///
/// Every line in the rollout JSONL file follows this structure with a timestamp
/// and a tagged item type. The `item` field uses serde flatten to embed the
/// type discriminator and payload at the same level.
///
/// # Example JSON
///
/// ```json
/// {
///   "timestamp": "2025-08-10T03:12:26.519Z",
///   "type": "message",
///   "payload": { ... }
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexRolloutLine {
    /// ISO 8601 timestamp with millisecond precision
    pub timestamp: String,
    /// The rollout item (type tag and payload are flattened)
    #[serde(flatten)]
    pub item: CodexRolloutItem,
}

impl CodexRolloutLine {
    /// Create a new rollout line with the current timestamp.
    pub fn new(item: CodexRolloutItem) -> Self {
        Self {
            timestamp: format_timestamp(Utc::now()),
            item,
        }
    }

    /// Create a new rollout line with a specific timestamp.
    pub fn with_timestamp(timestamp: DateTime<Utc>, item: CodexRolloutItem) -> Self {
        Self {
            timestamp: format_timestamp(timestamp),
            item,
        }
    }
}

/// Discriminated union of rollout item types.
///
/// Each variant represents a different kind of entry in a Codex rollout file.
/// The `type` field in the JSON is used as the discriminator.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CodexRolloutItem {
    /// Session metadata header (always first line)
    SessionMeta { payload: CodexSessionMetaPayload },
    /// A model-visible history item, as current Codex persists it. This is
    /// the shape the writer emits.
    ResponseItem { payload: CodexResponseItem },
    /// User or assistant message (legacy shape; read, never written)
    Message { payload: CodexMessagePayload },
    /// Local shell command execution (mapped from Bash tool)
    LocalShellCall { payload: CodexLocalShellCallPayload },
    /// Generic function/tool call
    FunctionCall { payload: CodexFunctionCallPayload },
    /// Function/tool call output (result of a function_call)
    FunctionCallOutput {
        payload: CodexFunctionCallOutputPayload,
    },
    /// Informational event message
    EventMsg { payload: CodexEventMsgPayload },
}

/// Payload for session_meta header entries.
///
/// Contains session metadata and optional git state information. The
/// [`CodexMeta`] fields are serialized directly under `payload`, as `codex`
/// writes and requires them; a header that nests them under `payload.meta`
/// (the shape older Agent Harbor writers produced) is still accepted when
/// read.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "CodexSessionMetaPayloadRepr")]
pub struct CodexSessionMetaPayload {
    /// Core session metadata
    #[serde(flatten)]
    pub meta: CodexMeta,
    /// Optional git repository state
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<CodexGitState>,
}

/// The header shapes [`CodexSessionMetaPayload`] reads.
#[derive(Deserialize)]
#[serde(untagged)]
enum CodexSessionMetaPayloadRepr {
    /// `payload.meta.{id,…}`: written by older Agent Harbor writers only.
    Nested {
        meta: CodexMeta,
        #[serde(default)]
        git: Option<CodexGitState>,
    },
    /// `payload.{id,…}`: what `codex` writes.
    Flat {
        #[serde(flatten)]
        meta: CodexMeta,
        #[serde(default)]
        git: Option<CodexGitState>,
    },
}

impl From<CodexSessionMetaPayloadRepr> for CodexSessionMetaPayload {
    fn from(repr: CodexSessionMetaPayloadRepr) -> Self {
        match repr {
            CodexSessionMetaPayloadRepr::Nested { meta, git }
            | CodexSessionMetaPayloadRepr::Flat { meta, git } => Self { meta, git },
        }
    }
}

/// Core session metadata fields.
///
/// These fields identify the session and provide context about the environment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexMeta {
    /// Unique session identifier (UUID v4)
    pub id: String,
    /// Session start timestamp (ISO 8601)
    pub timestamp: String,
    /// Current working directory at session start
    pub cwd: String,
    /// Originator identifier (typically "codex-cli")
    pub originator: String,
    /// CLI version string
    pub cli_version: String,
    /// Where the thread was started (`cli`, `vscode`, `exec`, ...)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional custom instructions provided to the session
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// Git repository state at session start.
///
/// Captures the git context for reproducibility and tracking.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexGitState {
    /// Current commit hash (short or full)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_hash: Option<String>,
    /// Current branch name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Remote repository URL
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
}

/// A `response_item` payload: one item of the model-visible history, in the
/// shape `codex` persists and replays to the model on resume.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CodexResponseItem {
    /// A user or assistant message.
    Message {
        /// `user` or `assistant` (`developer` for instructions `codex` adds)
        role: String,
        /// The message's content parts
        content: Vec<CodexResponseContent>,
    },
    /// A tool call made by the model.
    FunctionCall {
        /// Function/tool name
        name: String,
        /// JSON-encoded arguments string
        arguments: String,
        /// Identifier the matching `function_call_output` answers
        call_id: String,
    },
    /// The result of a `function_call`.
    FunctionCallOutput {
        /// The `call_id` of the call this answers
        call_id: String,
        /// The tool's output
        output: String,
    },
}

/// A content part of a [`CodexResponseItem::Message`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CodexResponseContent {
    /// Text the user (or `codex`) sent to the model
    InputText {
        /// The text
        text: String,
    },
    /// Text the model produced
    OutputText {
        /// The text
        text: String,
    },
}

/// Payload for legacy message entries.
///
/// Represents user or assistant messages with role-based content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexMessagePayload {
    /// Message role: "user", "assistant", or "system"
    pub role: String,
    /// Content blocks (text, tool_use, tool_result, etc.)
    pub content: Vec<CodexContentBlock>,
}

/// Content block within a message.
///
/// Messages contain an array of typed content blocks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CodexContentBlock {
    /// Text content block
    Text {
        /// The text content
        text: String,
    },
    /// Thinking/reasoning content (extended thinking)
    Thinking {
        /// The thinking content
        thinking: String,
    },
}

/// Payload for local_shell_call entries.
///
/// Represents shell command executions with status tracking and optional output.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexLocalShellCallPayload {
    /// Unique identifier for this call
    pub call_id: String,
    /// Execution status: "in_progress", "completed", "failed"
    pub status: String,
    /// Shell action details (command and working directory)
    pub action: CodexShellAction,
    /// Command output (present when status is "completed" or "failed")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// Shell action details for local_shell_call entries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexShellAction {
    /// The shell command to execute
    pub command: String,
    /// Working directory for command execution
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Payload for function_call entries.
///
/// Represents generic tool/function calls with JSON-encoded arguments.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexFunctionCallPayload {
    /// Function/tool name
    pub name: String,
    /// JSON-encoded arguments string
    pub arguments: String,
    /// Unique identifier for this call
    pub call_id: String,
}

/// Payload for function_call_output entries.
///
/// Contains the result of a function/tool call execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexFunctionCallOutputPayload {
    /// Unique identifier matching the original function_call
    pub call_id: String,
    /// Output content of the function execution
    pub output: String,
}

/// Payload for event_msg entries.
///
/// Events `codex` records next to the model-visible history: what it shows
/// for the thread (`user_message` and `agent_message` carry `message`,
/// `agent_reasoning` carries `text`) and other informational events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CodexEventMsgPayload {
    /// The event type (`user_message`, `agent_message`, `agent_reasoning`, ...)
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Event message content
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Event text (reasoning events)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Optional event level (info, warn, error)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
}

impl CodexEventMsgPayload {
    /// An event of type `kind` carrying `message`.
    fn with_message(kind: &str, message: &str) -> Self {
        Self {
            kind: Some(kind.to_string()),
            message: Some(message.to_string()),
            ..Self::default()
        }
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Format a DateTime<Utc> as an ISO 8601 timestamp string with millisecond precision.
///
/// Codex uses this format for all timestamps in rollout files.
fn format_timestamp(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Generate a unique call ID for tool executions.
///
/// Codex uses a "call_" prefix followed by alphanumeric characters.
fn generate_call_id() -> String {
    let uuid = Uuid::new_v4();
    let hex = uuid.as_simple().to_string();
    format!("call_{}", &hex[..24])
}

/// Get the user's home directory.
///
/// Falls back to /tmp if home directory cannot be determined.
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

// ============================================================================
// Codex Session Writer Implementation
// ============================================================================

/// Codex session writer implementation.
///
/// This writer generates session files in the JSONL "rollout" format used by
/// Codex CLI. The format starts with a session_meta header followed by rollout
/// items representing messages, shell calls, function calls, etc.
///
/// # Thread Safety
///
/// This type is `Send + Sync` and can be safely shared across threads.
///
/// # Example
///
/// ```rust
/// use ah_agents::CodexSessionWriter;
/// use ah_core::{AgentSessionWriter, AgentType};
///
/// let writer = CodexSessionWriter::new("0.130.0".to_string());
/// assert_eq!(writer.agent_type(), AgentType::Codex);
/// assert_eq!(writer.file_extension(), "rollout.jsonl");
/// ```
#[derive(Debug, Clone)]
pub struct CodexSessionWriter {
    /// Where the `cli_version` stamped on the `session_meta` header comes
    /// from.
    version: VersionStamp,
}

/// Where a [`CodexSessionWriter`] gets the `cli_version` it stamps. There is
/// deliberately no default version.
#[derive(Debug, Clone)]
enum VersionStamp {
    /// A version the caller resolved (`--target-version`, or the installed
    /// `codex --version` the CLI probed).
    Fixed(String),
    /// A fork: the forked session's recorded `cli_version`, else the
    /// installed Codex's.
    Inherited(Arc<InstalledVersion>),
}

/// A function that reports the installed Codex version.
type InstalledVersionProbe = dyn Fn() -> Result<String, String> + Send + Sync;

/// The installed Codex version, asked for at most once successfully per
/// writer, and only when a forked session records no version of its own. A
/// failed probe is not cached, so a fork after `codex` is installed works.
struct InstalledVersion {
    probe: Box<InstalledVersionProbe>,
    cached: OnceLock<String>,
}

impl std::fmt::Debug for InstalledVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstalledVersion").field("cached", &self.cached.get()).finish()
    }
}

impl InstalledVersion {
    fn get(&self) -> Result<String, String> {
        if let Some(version) = self.cached.get() {
            return Ok(version.clone());
        }
        let version = (self.probe)()?;
        Ok(self.cached.get_or_init(|| version).clone())
    }
}

impl VersionStamp {
    /// The `cli_version` for a session whose metadata is `metadata`.
    fn resolve(&self, metadata: &SessionMetadata) -> AhResult<String> {
        match self {
            Self::Fixed(version) => Ok(version.clone()),
            Self::Inherited(installed) => {
                if let Some(recorded) = metadata
                    .agent_version
                    .as_deref()
                    .map(str::trim)
                    .filter(|version| !version.is_empty())
                {
                    return Ok(recorded.to_string());
                }
                installed.get().map_err(|cause| {
                    ah_core::Error::agent_version_unknown(format!(
                        "cannot stamp a Codex cli_version on the forked session: the session \
                         being forked records none, and the installed Codex version is unknown \
                         ({cause})"
                    ))
                })
            }
        }
    }
}

impl CodexSessionWriter {
    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]): it writes thinking
    /// only as a display `agent_reasoning` event, which is not sent back to the model (a
    /// `reasoning` item needs the encrypted content the API issued), and skips the observed
    /// side effects that map to no rollout item; a terminal command becomes a `Bash` call.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::Thinking,
        WriterLoss::FileModification,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
    ];

    /// The output Codex itself gives a `function_call` that has none: its
    /// history normalization, run on every request it builds, inserts a
    /// `function_call_output` with exactly this text after such a call
    /// (`ensure_call_outputs_present`,
    /// `third-party/codex/codex-rs/core/src/context_manager/normalize.rs`).
    pub const ABORTED_CALL_OUTPUT: &'static str = "aborted";

    /// How this writer handles a dangling tool call (`ToolResult::no_result`):
    /// the registry declares that Codex synthesizes an aborted result for it
    /// (`SynthesizeAbortedResult`), so the writer writes the call with that
    /// very output, [`Self::ABORTED_CALL_OUTPUT`]. It never writes a result
    /// the tool did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling =
        DanglingCallHandling::ClosedAsInterrupted {
            native_form: "a `function_call_output` of \"aborted\" (codex-rs \
                      context_manager/normalize.rs, ensure_call_outputs_present)",
        };

    /// Create a new Codex session writer.
    ///
    /// # Arguments
    ///
    /// * `version` - Codex CLI version string to include in session metadata
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_agents::CodexSessionWriter;
    ///
    /// let writer = CodexSessionWriter::new("0.130.0".to_string());
    /// ```
    pub fn new(version: String) -> Self {
        Self {
            version: VersionStamp::Fixed(version),
        }
    }

    /// The writer the time-travel forker registers
    /// ([`crate::register_production_session_writers`]).
    ///
    /// A fork continues an existing Codex session, so the generated
    /// `session_meta` carries the `cli_version` that session recorded
    /// ([`SessionMetadata::agent_version`]). When it recorded none, it carries
    /// the version of the Codex the fork launches (the binary `CodexAgent`
    /// resolves: `AH_CODEX_BINARY`, a user-local install, then `PATH`). When
    /// that cannot be determined either, generating fails with an error
    /// saying so; no placeholder is ever stamped
    /// (`specs/Native-Session-Migration.md` R5).
    pub fn for_forks() -> Self {
        Self::for_forks_with_installed_version(|| {
            super::installed_version::launch_codex_version_blocking()
                .map(|(_, version)| version)
                .map_err(|err| err.to_string())
        })
    }

    /// [`Self::for_forks`] with the installed-version lookup supplied, for
    /// callers (and tests) that already know how to ask for it.
    pub fn for_forks_with_installed_version(
        probe: impl Fn() -> Result<String, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            version: VersionStamp::Inherited(Arc::new(InstalledVersion {
                probe: Box::new(probe),
                cached: OnceLock::new(),
            })),
        }
    }

    /// Serialize rollout lines to JSONL bytes.
    ///
    /// # Arguments
    ///
    /// * `lines` - Iterator of rollout lines to serialize
    ///
    /// # Returns
    ///
    /// A vector of bytes containing the JSONL content.
    fn lines_to_jsonl<'a>(
        &self,
        lines: impl Iterator<Item = &'a CodexRolloutLine>,
    ) -> std::result::Result<Vec<u8>, serde_json::Error> {
        let mut bytes = Vec::new();

        for line in lines {
            let json = serde_json::to_string(line)?;
            bytes.extend_from_slice(json.as_bytes());
            bytes.push(b'\n');
        }

        Ok(bytes)
    }

    /// Parse a JSONL file into rollout lines.
    ///
    /// # Arguments
    ///
    /// * `content` - The JSONL content as a byte slice
    ///
    /// # Returns
    ///
    /// A vector of rollout lines parsed from the content.
    #[cfg(test)]
    fn parse_jsonl(
        &self,
        content: &[u8],
    ) -> std::result::Result<Vec<CodexRolloutLine>, anyhow::Error> {
        let reader = BufReader::new(content);
        let mut lines = Vec::new();

        for (line_num, line_result) in reader.lines().enumerate() {
            let line = line_result?;
            if line.trim().is_empty() {
                continue;
            }

            let entry: CodexRolloutLine = serde_json::from_str(&line).map_err(|e| {
                anyhow::anyhow!("Failed to parse JSONL line {}: {}", line_num + 1, e)
            })?;
            lines.push(entry);
        }

        Ok(lines)
    }

    /// Create the session_meta header line for the thread `thread_id`.
    ///
    /// The fields sit directly under `payload`, as `codex` requires: a header
    /// that nests them under `payload.meta` makes `codex` report the rollout
    /// as empty.
    fn create_session_meta_header(
        &self,
        session_metadata: &SessionMetadata,
        thread_id: &str,
        cli_version: &str,
    ) -> CodexRolloutLine {
        let meta = CodexMeta {
            id: thread_id.to_string(),
            timestamp: format_timestamp(session_metadata.started_at),
            cwd: session_metadata.cwd.to_string_lossy().to_string(),
            originator: DEFAULT_ORIGINATOR.to_string(),
            cli_version: cli_version.to_string(),
            source: Some(DEFAULT_SOURCE.to_string()),
            instructions: None,
        };

        let git = session_metadata.git_branch.as_ref().map(|branch| CodexGitState {
            commit_hash: None,
            branch: Some(branch.clone()),
            repository_url: None,
        });

        CodexRolloutLine::with_timestamp(
            session_metadata.started_at,
            CodexRolloutItem::SessionMeta {
                payload: CodexSessionMetaPayload { meta, git },
            },
        )
    }

    /// The lines of one user turn: the `response_item` message the model sees
    /// and the `user_message` event `codex` shows and previews the thread by.
    fn user_turn_lines(timestamp: DateTime<Utc>, text: &str) -> [CodexRolloutLine; 2] {
        [
            CodexRolloutLine::with_timestamp(
                timestamp,
                CodexRolloutItem::ResponseItem {
                    payload: CodexResponseItem::Message {
                        role: "user".to_string(),
                        content: vec![CodexResponseContent::InputText {
                            text: text.to_string(),
                        }],
                    },
                },
            ),
            CodexRolloutLine::with_timestamp(
                timestamp,
                CodexRolloutItem::EventMsg {
                    payload: CodexEventMsgPayload::with_message("user_message", text),
                },
            ),
        ]
    }

    /// The lines of one tool call: the `function_call` and the
    /// `function_call_output` that answers it. A call is never written
    /// without its output, which the model API would reject.
    fn tool_call_lines(
        timestamp: DateTime<Utc>,
        name: &str,
        arguments: String,
        output: String,
    ) -> [CodexRolloutLine; 2] {
        let call_id = generate_call_id();
        [
            CodexRolloutLine::with_timestamp(
                timestamp,
                CodexRolloutItem::ResponseItem {
                    payload: CodexResponseItem::FunctionCall {
                        name: name.to_string(),
                        arguments,
                        call_id: call_id.clone(),
                    },
                },
            ),
            CodexRolloutLine::with_timestamp(
                timestamp,
                CodexRolloutItem::ResponseItem {
                    payload: CodexResponseItem::FunctionCallOutput { call_id, output },
                },
            ),
        ]
    }

    /// Convert observed events to Codex rollout lines.
    ///
    /// Each event maps to the items `codex` itself records for it:
    /// - `UserMessage` -> `response_item` user message + `user_message` event
    /// - `AgentMessage` -> `response_item` assistant message + `agent_message`
    ///   event
    /// - `AgentMessage` (thinking) -> `agent_reasoning` event only (see the
    ///   module docs)
    /// - `ToolExecution` -> `function_call` (the tool's own name and
    ///   arguments) + `function_call_output`; a dangling call's output is
    ///   [`Self::ABORTED_CALL_OUTPUT`] ([`Self::DANGLING_TOOL_CALLS`])
    /// - `TerminalCommand` -> a `Bash` `function_call` + a
    ///   `function_call_output` stating how the command exited
    ///
    /// # Arguments
    ///
    /// * `timeline` - The event timeline to convert
    /// * `up_to_event_index` - Convert events up to (but not including) this index
    /// * `session_metadata` - Session metadata for the header
    /// * `thread_id` - The thread UUID the header records
    ///
    /// # Returns
    ///
    /// A vector of Codex rollout lines including the session_meta header.
    fn events_to_lines(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
        thread_id: &str,
        cli_version: &str,
    ) -> Vec<CodexRolloutLine> {
        let mut lines: Vec<CodexRolloutLine> = Vec::new();

        // Always start with the session_meta header
        lines.push(self.create_session_meta_header(session_metadata, thread_id, cli_version));

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking: true,
                } => {
                    lines.push(CodexRolloutLine::with_timestamp(
                        event.started_at,
                        CodexRolloutItem::EventMsg {
                            payload: CodexEventMsgPayload {
                                kind: Some("agent_reasoning".to_string()),
                                text: Some(content.clone()),
                                ..CodexEventMsgPayload::default()
                            },
                        },
                    ));
                }

                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking: false,
                } => {
                    lines.push(CodexRolloutLine::with_timestamp(
                        event.started_at,
                        CodexRolloutItem::ResponseItem {
                            payload: CodexResponseItem::Message {
                                role: "assistant".to_string(),
                                content: vec![CodexResponseContent::OutputText {
                                    text: content.clone(),
                                }],
                            },
                        },
                    ));
                    lines.push(CodexRolloutLine::with_timestamp(
                        event.started_at,
                        CodexRolloutItem::EventMsg {
                            payload: CodexEventMsgPayload::with_message("agent_message", content),
                        },
                    ));
                }

                ObservedEventKind::UserMessage { content } => {
                    lines.extend(Self::user_turn_lines(event.started_at, content));
                }

                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let arguments =
                        serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
                    let output = if result.is_no_result() {
                        Self::ABORTED_CALL_OUTPUT.to_string()
                    } else {
                        result.content.clone()
                    };
                    lines.extend(Self::tool_call_lines(
                        event.started_at,
                        tool_name,
                        arguments,
                        output,
                    ));
                }

                ObservedEventKind::TerminalCommand {
                    command,
                    args,
                    exit_code,
                    ..
                } => {
                    let full_command = if args.is_empty() {
                        command.clone()
                    } else {
                        format!("{} {}", command, args.join(" "))
                    };
                    let arguments = serde_json::json!({ "command": full_command }).to_string();
                    let output = match exit_code {
                        Some(code) => format!("exit code {code}"),
                        None => "terminated by a signal".to_string(),
                    };
                    lines.extend(Self::tool_call_lines(
                        event.started_at,
                        "Bash",
                        arguments,
                        output,
                    ));
                }

                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {
                    // These event types are not directly represented in Codex rollout format
                    // They are typically side effects of tool executions
                    // or session-level metadata handled elsewhere
                    continue;
                }
            }
        }

        lines
    }

    /// Find FunctionCall call_ids that have no matching FunctionCallOutput.
    #[cfg(test)]
    fn find_dangling_function_call_ids(lines: &[CodexRolloutLine]) -> Vec<String> {
        let mut call_ids: Vec<String> = Vec::new();
        let mut output_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

        for line in lines {
            match &line.item {
                CodexRolloutItem::FunctionCall { payload } => {
                    call_ids.push(payload.call_id.clone());
                }
                CodexRolloutItem::ResponseItem {
                    payload: CodexResponseItem::FunctionCall { call_id, .. },
                } => {
                    call_ids.push(call_id.clone());
                }
                CodexRolloutItem::FunctionCallOutput { payload } => {
                    output_ids.insert(payload.call_id.clone());
                }
                CodexRolloutItem::ResponseItem {
                    payload: CodexResponseItem::FunctionCallOutput { call_id, .. },
                } => {
                    output_ids.insert(call_id.clone());
                }
                _ => {}
            }
        }

        call_ids.into_iter().filter(|id| !output_ids.contains(id)).collect()
    }
}

/// The thread ID in the `session_meta` header of the rollout `lines`, flat
/// (`payload.id`) or legacy-nested (`payload.meta.id`).
fn header_thread_id(lines: &[serde_json::Value]) -> Option<String> {
    let header = lines.first().filter(|line| line.get("type") == Some(&"session_meta".into()))?;
    let payload = header.get("payload")?;
    payload
        .get("id")
        .or_else(|| payload.get("meta").and_then(|meta| meta.get("id")))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

impl AgentSessionWriter for CodexSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Codex
    }

    /// The content reports the thread UUID it stores
    /// ([`SessionFileContent::native_session_id`]), which `codex resume`
    /// takes: the recorded session ID when it is a UUID, else a fresh one.
    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        // Validate the event index
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {} is out of bounds (timeline has {} events)",
                up_to_event_index,
                timeline.len()
            )));
        }

        let cli_version = self.version.resolve(session_metadata)?;
        let thread_id = thread_id_for(&session_metadata.session_id);

        // Convert observed events to rollout lines
        let lines = self.events_to_lines(
            timeline,
            up_to_event_index,
            session_metadata,
            &thread_id,
            &cli_version,
        );

        // Serialize to JSONL
        let bytes = self.lines_to_jsonl(lines.iter()).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize session lines: {}", e))
        })?;

        Ok(
            SessionFileContent::with_auto_checksum(bytes, JSONL_MIME_TYPE)
                .with_native_session_id(thread_id),
        )
    }

    /// Keeps the `session_meta` header and the first `up_to_event_index`
    /// lines after it, whatever their type: a rollout `codex` wrote carries
    /// line types this writer never emits (`turn_context`, `world_state`,
    /// ...), and they are kept verbatim. The content reports the header's
    /// thread ID.
    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        timeline: &ObservedEventTimeline,
    ) -> AhResult<SessionFileContent> {
        // Read the original file
        let content = std::fs::read(original_path).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to read session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        // Parse each line as JSON; the line types are not interpreted.
        let mut lines: Vec<serde_json::Value> = Vec::new();
        for (line_num, line) in BufReader::new(content.as_slice()).lines().enumerate() {
            let line = line.map_err(|e| {
                ah_core::Error::generic(format!(
                    "Failed to read session file '{}': {}",
                    original_path.display(),
                    e
                ))
            })?;
            if line.trim().is_empty() {
                continue;
            }
            lines.push(serde_json::from_str(&line).map_err(|e| {
                ah_core::Error::generic(format!(
                    "Failed to parse session file '{}': line {}: {}",
                    original_path.display(),
                    line_num + 1,
                    e
                ))
            })?);
        }

        // Always keep the session_meta header (first line)
        // Then trim the remaining lines based on the event index
        // The +1 accounts for the session_meta header line
        let line_count = std::cmp::min(up_to_event_index + 1, lines.len());

        // Also validate against the timeline if it has fewer events
        let actual_count = std::cmp::min(line_count, timeline.len() + 1);
        lines.truncate(actual_count);

        // Serialize back to JSONL
        let mut bytes = Vec::new();
        for line in &lines {
            serde_json::to_writer(&mut bytes, line).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize trimmed session: {}", e))
            })?;
            bytes.push(b'\n');
        }

        let trimmed = SessionFileContent::with_auto_checksum(bytes, JSONL_MIME_TYPE);
        Ok(match header_thread_id(&lines) {
            Some(thread_id) => trimmed.with_native_session_id(thread_id),
            None => trimmed,
        })
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        // A user turn, as `codex` records one.
        for line in Self::user_turn_lines(Utc::now(), message) {
            let line_json = serde_json::to_string(&line).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize user message: {}", e))
            })?;
            session_content.bytes.extend_from_slice(line_json.as_bytes());
            session_content.bytes.push(b'\n');
        }

        // Update the checksum
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);

        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // Codex stores sessions at: ~/.codex/sessions/YYYY/MM/DD/
        // The date component is determined at runtime, so we return the base path
        let home = dirs_home();
        home.join(".codex").join("sessions")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ObservedEventKind, ToolResult as AhToolResult};
    use std::path::PathBuf;

    // ========================================================================
    // Test Helpers
    // ========================================================================

    /// Helper to create a test timeline with sample events.
    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "test-session-001".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_git_branch("main")
        .with_model("gpt-4");

        let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        // Add an agent message event
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll help you with that task.".to_string(),
                is_thinking: false,
            },
            0,
        ));

        // Add a Bash tool execution event
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({
                    "command": "ls -la",
                    "cwd": "/home/user/project"
                }),
                result: AhToolResult::success("file1.txt\nfile2.txt"),
                duration_ms: 15,
            },
            100,
        ));

        // Add a non-Bash tool execution event
        timeline.push_event(ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({
                    "file_path": "/home/user/project/src/main.rs"
                }),
                result: AhToolResult::success("fn main() {\n    println!(\"Hello, world!\");\n}"),
                duration_ms: 10,
            },
            200,
        ));

        // Add another agent message
        timeline.push_event(ObservedEvent::new(
            "event-004".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I found the main function in your code.".to_string(),
                is_thinking: false,
            },
            300,
        ));

        timeline
    }

    // ========================================================================
    // Unit Tests from Verification Requirements
    // ========================================================================

    /// Test that session_meta header matches Codex format.
    ///
    /// Verification requirement: test_codex_session_meta_format
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_session_meta_format() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Parse the first line (session_meta header)
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let first_line = content_str.lines().next().expect("Should have at least one line");
        let line: CodexRolloutLine =
            serde_json::from_str(first_line).expect("Failed to parse first line");

        // Verify it's a session_meta item
        match &line.item {
            CodexRolloutItem::SessionMeta { payload } => {
                // The recorded ID is not a UUID, so the header carries a
                // fresh thread UUID, which the content reports.
                Uuid::parse_str(&payload.meta.id).expect("the thread id is a UUID");
                assert_eq!(
                    content.native_session_id.as_deref(),
                    Some(payload.meta.id.as_str())
                );
                assert_eq!(payload.meta.cwd, "/home/user/project");
                assert_eq!(payload.meta.originator, "codex-cli");
                assert_eq!(payload.meta.cli_version, "0.130.0");
                assert_eq!(payload.meta.source.as_deref(), Some("cli"));
                assert!(payload.meta.instructions.is_none());

                // Verify git state
                assert!(payload.git.is_some());
                let git = payload.git.as_ref().unwrap();
                assert_eq!(git.branch, Some("main".to_string()));

                // Verify timestamp format (ISO 8601 with milliseconds)
                assert!(line.timestamp.contains("T"));
                assert!(line.timestamp.ends_with("Z"));
            }
            _ => panic!("Expected SessionMeta item, got {:?}", line.item),
        }
    }

    /// The thread fields sit directly under `payload`, as `codex` requires:
    /// it reports a rollout whose header nests them under `payload.meta` as
    /// empty.
    #[test]
    #[serial_test::parallel(env)]
    fn session_meta_fields_are_flat_under_payload() {
        let writer = CodexSessionWriter::new("0.162.1".to_string());
        let timeline = create_test_timeline();
        let content =
            writer.generate_session_file(&timeline, 0, &timeline.session).expect("generate");
        let header: serde_json::Value =
            serde_json::from_str(content.as_str().expect("UTF-8").lines().next().expect("header"))
                .expect("JSON");
        assert_eq!(header["type"], "session_meta");
        let payload = &header["payload"];
        assert!(payload.get("meta").is_none(), "no nested meta: {payload}");
        for field in [
            "id",
            "timestamp",
            "cwd",
            "originator",
            "cli_version",
            "source",
        ] {
            assert!(
                payload[field].is_string(),
                "payload.{field} missing: {payload}"
            );
        }
        assert_eq!(payload["git"]["branch"], "main");
    }

    /// A header in the nested shape older Agent Harbor writers produced is
    /// still read.
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_nested_session_meta_is_still_read() {
        let line: CodexRolloutLine = serde_json::from_str(
            r#"{"timestamp":"2025-01-15T12:00:00.000Z","type":"session_meta","payload":{"meta":{"id":"legacy-1","timestamp":"2025-01-15T12:00:00.000Z","cwd":"/workspace","originator":"codex-cli","cli_version":"0.1.0"},"git":{"branch":"main"}}}"#,
        )
        .expect("parse legacy header");
        match line.item {
            CodexRolloutItem::SessionMeta { payload } => {
                assert_eq!(payload.meta.id, "legacy-1");
                assert_eq!(payload.meta.cwd, "/workspace");
                assert_eq!(
                    payload.git.and_then(|git| git.branch).as_deref(),
                    Some("main")
                );
            }
            other => panic!("expected session_meta, got {other:?}"),
        }
    }

    /// A recorded session ID that is a UUID (a Codex thread being forked) is
    /// kept; anything else gets a fresh UUID, because `codex resume` takes
    /// only a UUID or a thread name. Either way the content reports it.
    #[test]
    #[serial_test::parallel(env)]
    fn thread_id_is_the_recorded_uuid_or_a_fresh_one() {
        let writer = CodexSessionWriter::new("0.162.1".to_string());
        let recorded = "0199f0a0-1111-7222-8333-444455556666";
        let timeline = ObservedEventTimeline::new(
            AgentType::Codex,
            SessionMetadata::new(recorded.to_string(), PathBuf::from("/w")),
        );
        let content = writer.generate_session_file(&timeline, 0, &timeline.session).expect("gen");
        assert_eq!(content.native_session_id.as_deref(), Some(recorded));
        assert_eq!(session_meta_id(&content.bytes), recorded);

        let timeline = ObservedEventTimeline::new(
            AgentType::Codex,
            SessionMetadata::new("ah-session-42".to_string(), PathBuf::from("/w")),
        );
        let first = writer.generate_session_file(&timeline, 0, &timeline.session).expect("gen");
        let second = writer.generate_session_file(&timeline, 0, &timeline.session).expect("gen");
        let minted = first.native_session_id.clone().expect("a thread id");
        Uuid::parse_str(&minted).expect("a UUID");
        assert_eq!(session_meta_id(&first.bytes), minted);
        assert_ne!(
            second.native_session_id, first.native_session_id,
            "each generated rollout is a new thread"
        );
    }

    /// Test that rollout items match the items current Codex records.
    ///
    /// Verification requirement: test_codex_rollout_item_types
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_rollout_item_types() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // 1 session_meta + per agent message a response_item and an
        // agent_message event + per tool a function_call and its output.
        assert_eq!(lines.len(), 9, "Should have 9 lines");

        assert!(matches!(
            &lines[0].item,
            CodexRolloutItem::SessionMeta { .. }
        ));
        assert!(matches!(
            &lines[1].item,
            CodexRolloutItem::ResponseItem { payload: CodexResponseItem::Message { role, .. } }
                if role == "assistant"
        ));
        assert!(matches!(
            &lines[2].item,
            CodexRolloutItem::EventMsg { payload } if payload.kind.as_deref() == Some("agent_message")
        ));
        for (index, tool) in [(3, "Bash"), (5, "Read")] {
            assert!(
                matches!(
                    &lines[index].item,
                    CodexRolloutItem::ResponseItem {
                        payload: CodexResponseItem::FunctionCall { name, .. }
                    } if name == tool
                ),
                "line {index} should be the {tool} function_call: {:?}",
                lines[index].item
            );
            assert!(matches!(
                &lines[index + 1].item,
                CodexRolloutItem::ResponseItem {
                    payload: CodexResponseItem::FunctionCallOutput { .. }
                }
            ));
        }
        assert!(matches!(
            &lines[7].item,
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::Message { .. }
            }
        ));
        assert!(matches!(&lines[8].item, CodexRolloutItem::EventMsg { .. }));
        assert!(CodexSessionWriter::find_dangling_function_call_ids(&lines).is_empty());
    }

    /// A Bash tool execution is a `function_call` named after the tool with
    /// its own arguments, answered by a `function_call_output`.
    ///
    /// Verification requirement: test_codex_local_shell_call_format
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_local_shell_call_format() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        let call_id = match &lines[3].item {
            CodexRolloutItem::ResponseItem {
                payload:
                    CodexResponseItem::FunctionCall {
                        name,
                        arguments,
                        call_id,
                    },
            } => {
                assert_eq!(name, "Bash");
                assert!(
                    call_id.starts_with("call_"),
                    "call_id should start with 'call_'"
                );
                let args: serde_json::Value =
                    serde_json::from_str(arguments).expect("Arguments should be valid JSON");
                assert_eq!(args["command"], "ls -la");
                assert_eq!(args["cwd"], "/home/user/project");
                call_id.clone()
            }
            other => panic!("Expected the Bash function_call, got {other:?}"),
        };
        match &lines[4].item {
            CodexRolloutItem::ResponseItem {
                payload:
                    CodexResponseItem::FunctionCallOutput {
                        call_id: id,
                        output,
                    },
            } => {
                assert_eq!(id, &call_id);
                assert!(
                    output.contains("file1.txt"),
                    "Output should contain file listing"
                );
            }
            other => panic!("Expected the Bash function_call_output, got {other:?}"),
        }

        // Verify JSON serialization roundtrip
        let json = serde_json::to_string(&lines[3]).expect("Failed to serialize");
        let deserialized: CodexRolloutLine =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(
            lines[3], deserialized,
            "Serialization roundtrip should preserve data"
        );
    }

    /// Test FunctionCall serialization format.
    ///
    /// Verification requirement: test_codex_function_call_format
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_function_call_format() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // The Read function_call (index 5)
        let function_call_line = &lines[5];

        match &function_call_line.item {
            CodexRolloutItem::ResponseItem {
                payload:
                    CodexResponseItem::FunctionCall {
                        name,
                        arguments,
                        call_id,
                    },
            } => {
                assert_eq!(name, "Read", "Function name should be 'Read'");
                assert!(
                    call_id.starts_with("call_"),
                    "call_id should start with 'call_'"
                );
                let args: serde_json::Value =
                    serde_json::from_str(arguments).expect("Arguments should be valid JSON");
                assert!(
                    args.get("file_path").is_some(),
                    "Arguments should contain file_path"
                );
            }
            _ => panic!(
                "Expected FunctionCall item, got {:?}",
                function_call_line.item
            ),
        }

        // The raw line is `codex`'s shape.
        let raw: serde_json::Value =
            serde_json::to_value(function_call_line).expect("Failed to serialize");
        assert_eq!(raw["type"], "response_item");
        assert_eq!(raw["payload"]["type"], "function_call");

        // Verify JSON serialization roundtrip
        let json = serde_json::to_string(function_call_line).expect("Failed to serialize");
        let deserialized: CodexRolloutLine =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(
            function_call_line, &deserialized,
            "Serialization roundtrip should preserve data"
        );
    }

    // ========================================================================
    // Additional Tests
    // ========================================================================

    /// Test that CodexSessionWriter generates valid session files.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_session_writer_generation() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Generate session file with all events
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Verify MIME type
        assert_eq!(content.mime_type, "application/x-jsonlines");

        // Verify content is not empty
        assert!(!content.is_empty());

        // Verify checksum is valid
        assert!(content.verify_checksum());

        // Parse the content and verify each line is valid JSON
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        for (i, line) in content_str.lines().enumerate() {
            let parsed: serde_json::Result<CodexRolloutLine> = serde_json::from_str(line);
            assert!(
                parsed.is_ok(),
                "Line {} should be valid JSON: {}",
                i + 1,
                line
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_session_writer_preserves_user_messages() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let metadata = SessionMetadata::new(
            "test-session-user-message".to_string(),
            PathBuf::from("/home/user/project"),
        );
        let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);
        timeline.push_event(ObservedEvent::new(
            "user-001".to_string(),
            ObservedEventKind::UserMessage {
                content: "Please inspect the failing tests.".to_string(),
            },
            0,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<CodexRolloutLine> = content_str
            .lines()
            .map(|line| serde_json::from_str(line).expect("line should parse"))
            .collect();

        assert_eq!(
            lines.len(),
            3,
            "session_meta plus the user message and its user_message event"
        );
        match &lines[1].item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::Message { role, content },
            } => {
                assert_eq!(role, "user");
                assert_eq!(
                    content,
                    &vec![CodexResponseContent::InputText {
                        text: "Please inspect the failing tests.".to_string()
                    }]
                );
            }
            other => panic!("expected user message line, got {other:?}"),
        }
        match &lines[2].item {
            CodexRolloutItem::EventMsg { payload } => {
                assert_eq!(payload.kind.as_deref(), Some("user_message"));
                assert_eq!(
                    payload.message.as_deref(),
                    Some("Please inspect the failing tests.")
                );
            }
            other => panic!("expected user_message event, got {other:?}"),
        }
    }

    /// Test trimming to event index works correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_session_writer_trim_to_event() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Generate full session first
        let full_content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate full session file");

        // Write to a temp file
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.rollout.jsonl");
        std::fs::write(&temp_file, &full_content.bytes).expect("Failed to write temp file");

        // Trim to first 2 events (should keep header + 2 event lines = 3 lines)
        let trimmed = writer
            .trim_session_file(&temp_file, 2, &timeline)
            .expect("Failed to trim session file");

        // Verify trimmed content
        let trimmed_str = trimmed.as_str().expect("Trimmed content should be valid UTF-8");
        let lines: Vec<&str> = trimmed_str.lines().collect();
        assert_eq!(lines.len(), 3, "Should have 3 lines (1 header + 2 events)");

        // Verify checksum is valid
        assert!(trimmed.verify_checksum());

        // The trimmed rollout reports the thread it stores.
        assert_eq!(trimmed.native_session_id, full_content.native_session_id);
    }

    /// Trimming a rollout `codex` wrote keeps line types the writer never
    /// emits, verbatim, and reports the header's thread ID.
    #[test]
    #[serial_test::parallel(env)]
    fn trim_keeps_line_types_the_writer_does_not_model() {
        let writer = CodexSessionWriter::new("0.162.1".to_string());
        let timeline = create_test_timeline();
        let rollout = [
            r#"{"timestamp":"2026-10-18T10:00:00.000Z","type":"session_meta","payload":{"id":"0199f0a0-1111-7222-8333-444455556666","timestamp":"2026-10-18T10:00:00.000Z","cwd":"/w","originator":"codex-cli","cli_version":"0.162.1"}}"#,
            r#"{"timestamp":"2026-10-18T10:00:01.000Z","type":"turn_context","payload":{"cwd":"/w","model":"m"}}"#,
            r#"{"timestamp":"2026-10-18T10:00:02.000Z","type":"world_state","payload":{"full":true}}"#,
            r#"{"timestamp":"2026-10-18T10:00:03.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"x"}]}}"#,
        ];
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let path = temp_dir.path().join("rollout.jsonl");
        std::fs::write(&path, rollout.join("\n") + "\n").expect("write rollout");

        let trimmed = writer.trim_session_file(&path, 2, &timeline).expect("trim");
        let lines: Vec<serde_json::Value> = trimmed
            .as_str()
            .expect("UTF-8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("JSON"))
            .collect();
        let expected: Vec<serde_json::Value> = rollout[..3]
            .iter()
            .map(|line| serde_json::from_str(line).expect("JSON"))
            .collect();
        assert_eq!(lines, expected);
        assert_eq!(
            trimmed.native_session_id.as_deref(),
            Some("0199f0a0-1111-7222-8333-444455556666")
        );
    }

    /// Test message injection works correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_session_writer_inject_message() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Generate a session file
        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let original_len = content.len();
        let original_checksum = content.checksum.clone();

        // Inject a user message
        writer
            .inject_message(&mut content, "Please continue with the analysis.")
            .expect("Failed to inject message");

        // Verify content grew
        assert!(content.len() > original_len);

        // Verify checksum changed
        assert_ne!(content.checksum, original_checksum);

        // Verify new checksum is valid
        assert!(content.verify_checksum());

        // Parse and verify the injected message
        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(
            lines.len(),
            11,
            "Should have 11 lines after injection (9 generated lines + the injected turn's 2)"
        );

        // The injected user turn: the message the model sees, then the event.
        let message: CodexRolloutLine =
            serde_json::from_str(lines[9]).expect("Failed to parse injected message");
        match &message.item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::Message { role, content },
            } => {
                assert_eq!(role, "user", "Role should be 'user'");
                assert_eq!(
                    content,
                    &vec![CodexResponseContent::InputText {
                        text: "Please continue with the analysis.".to_string()
                    }]
                );
            }
            _ => panic!("Expected a user message, got {:?}", message.item),
        }
        let event: CodexRolloutLine =
            serde_json::from_str(lines[10]).expect("Failed to parse injected event");
        match &event.item {
            CodexRolloutItem::EventMsg { payload } => {
                assert_eq!(payload.kind.as_deref(), Some("user_message"));
                assert_eq!(
                    payload.message.as_deref(),
                    Some("Please continue with the analysis.")
                );
            }
            _ => panic!("Expected a user_message event, got {:?}", event.item),
        }

        // Injection does not change the thread the content is stored under.
        assert!(content.native_session_id.is_some());
    }

    /// Test generating partial session file.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_partial_session() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Generate session with only first event
        let content = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session file");

        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        // 1 session_meta header + the agent message's response_item and event
        assert_eq!(lines.len(), 3, "Should have 3 lines");
    }

    /// Test generating empty session file (just header).
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_empty_session() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Generate session with no events (just header)
        let content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate empty session file");

        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        // Just the session_meta header
        assert_eq!(lines.len(), 1, "Should have 1 line (header only)");

        // Verify it's the header
        let first_line: CodexRolloutLine =
            serde_json::from_str(lines[0]).expect("Failed to parse first line");
        assert!(
            matches!(first_line.item, CodexRolloutItem::SessionMeta { .. }),
            "Should be SessionMeta"
        );
    }

    /// Test error handling for out-of-bounds event index.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_session_out_of_bounds() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Try to generate with index beyond timeline length
        let result = writer.generate_session_file(&timeline, 100, &timeline.session);

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("out of bounds"));
    }

    /// Test file extension.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_extension() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        assert_eq!(writer.file_extension(), "rollout.jsonl");
    }

    /// Test storage pattern.
    #[test]
    #[serial_test::parallel(env)]
    fn test_storage_pattern() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));

        // Should end with .codex/sessions
        // Use forward-slash normalization for cross-platform comparison
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        assert!(
            pattern_str.ends_with(".codex/sessions"),
            "Expected pattern ending with .codex/sessions, got: {}",
            pattern_str,
        );
    }

    /// Test agent type.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        assert_eq!(writer.agent_type(), AgentType::Codex);
    }

    /// Test Clone implementation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_clone() {
        let writer1 = CodexSessionWriter::new("0.130.0".to_string());
        let writer2 = writer1.clone();
        assert_eq!(writer1.agent_type(), writer2.agent_type());
        let timeline = create_test_timeline();
        let header = |writer: &CodexSessionWriter| {
            session_meta_cli_version(
                &writer
                    .generate_session_file(&timeline, timeline.len(), &timeline.session)
                    .expect("generate")
                    .bytes,
            )
        };
        assert_eq!(header(&writer1), header(&writer2));
    }

    // ========================================================================
    // cli_version (R5): no placeholder
    // ========================================================================

    /// The `cli_version` of the `session_meta` header in `bytes`.
    fn session_meta_cli_version(bytes: &[u8]) -> String {
        let text = std::str::from_utf8(bytes).expect("UTF-8");
        let first = text.lines().next().expect("a session_meta header");
        let line: CodexRolloutLine = serde_json::from_str(first).expect("parse header");
        match line.item {
            CodexRolloutItem::SessionMeta { payload } => payload.meta.cli_version,
            other => panic!("expected session_meta first, got {other:?}"),
        }
    }

    /// The thread `id` of the `session_meta` header in `bytes`.
    fn session_meta_id(bytes: &[u8]) -> String {
        let text = std::str::from_utf8(bytes).expect("UTF-8");
        let first = text.lines().next().expect("a session_meta header");
        let line: CodexRolloutLine = serde_json::from_str(first).expect("parse header");
        match line.item {
            CodexRolloutItem::SessionMeta { payload } => payload.meta.id,
            other => panic!("expected session_meta first, got {other:?}"),
        }
    }

    /// A fork writer whose installed-version lookup answers `answer` and
    /// counts how often it was asked.
    fn fork_writer(
        answer: Result<&'static str, &'static str>,
    ) -> (CodexSessionWriter, Arc<std::sync::atomic::AtomicUsize>) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        let writer = CodexSessionWriter::for_forks_with_installed_version(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            answer.map(str::to_string).map_err(str::to_string)
        });
        (writer, calls)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_keeps_the_cli_version_its_source_session_recorded() {
        let (writer, calls) = fork_writer(Ok("0.999.0"));
        let mut timeline = create_test_timeline();
        timeline.session = timeline.session.clone().with_agent_version("0.128.0");
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(session_meta_cli_version(&content.bytes), "0.128.0");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the installed codex is not asked when the source records a version"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_without_a_recorded_cli_version_gets_the_installed_one_asked_once() {
        let (writer, calls) = fork_writer(Ok("0.131.0"));
        let timeline = create_test_timeline();
        assert_eq!(timeline.session.agent_version, None);
        for _ in 0..2 {
            let content = writer
                .generate_session_file(&timeline, timeline.len(), &timeline.session)
                .expect("generate");
            assert_eq!(session_meta_cli_version(&content.bytes), "0.131.0");
        }
        // A blank recorded version counts as none.
        let mut blank = timeline.clone();
        blank.session.agent_version = Some("  ".to_string());
        let content = writer
            .generate_session_file(&blank, blank.len(), &blank.session)
            .expect("generate");
        assert_eq!(session_meta_cli_version(&content.bytes), "0.131.0");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the installed version is cached by the writer"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_with_no_cli_version_anywhere_is_refused_and_never_stamps_a_placeholder() {
        let (writer, calls) = fork_writer(Err("`codex` was not found on PATH"));
        let timeline = create_test_timeline();
        let err = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect_err("no version to stamp");
        assert!(
            matches!(err, ah_core::Error::AgentVersionUnknown { .. }),
            "the refusal is typed, so callers can report it: {err:?}"
        );
        let message = err.to_string();
        assert!(message.contains("records none"), "{message}");
        assert!(message.contains("not found on PATH"), "{message}");
        assert!(!message.contains("0.1.0"), "{message}");
        // A failure is not cached: the next attempt asks again.
        assert!(writer.generate_session_file(&timeline, 0, &timeline.session).is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// A fork writer whose installed-version lookup runs a stand-in `codex`
    /// (as [`CodexSessionWriter::for_forks`] runs the launch binary) stamps
    /// that binary's version; the retired `0.1.0` placeholder never appears.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_writer_probing_a_stand_in_codex_stamps_its_version() {
        let temp = tempfile::tempdir().expect("temp dir");
        let codex = temp.path().join("codex");
        ah_test_process_tree::write_executable(&codex, "#!/bin/sh\necho 'codex-cli 0.177.0'\n")
            .expect("write codex");
        let writer = CodexSessionWriter::for_forks_with_installed_version(move || {
            crate::installed_version::version_of_blocking(
                &codex,
                crate::installed_version::VERSION_PROBE_TIMEOUT,
            )
            .map_err(|err| err.to_string())
        });
        let timeline = create_test_timeline();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(session_meta_cli_version(&content.bytes), "0.177.0");
        assert!(!content.as_str().expect("UTF-8").contains("\"0.1.0\""));
    }

    /// Test thinking messages are preserved.
    #[test]
    #[serial_test::parallel(env)]
    fn test_thinking_messages_preserved() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        // Add a thinking message
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Let me think about this...".to_string(),
                is_thinking: true,
            },
            0,
        ));

        // Add a regular message
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Here is my response.".to_string(),
                is_thinking: false,
            },
            100,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Header + the reasoning event + the response's item and event
        assert_eq!(lines.len(), 4);

        // Thinking is an agent_reasoning event, never a model-visible item.
        match &lines[1].item {
            CodexRolloutItem::EventMsg { payload } => {
                assert_eq!(payload.kind.as_deref(), Some("agent_reasoning"));
                assert_eq!(payload.text.as_deref(), Some("Let me think about this..."));
            }
            other => panic!("Expected agent_reasoning event, got {other:?}"),
        }

        // Verify regular message
        match &lines[2].item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::Message { role, content },
            } => {
                assert_eq!(role, "assistant");
                assert_eq!(
                    content,
                    &vec![CodexResponseContent::OutputText {
                        text: "Here is my response.".to_string()
                    }]
                );
            }
            other => panic!("Expected assistant message, got {other:?}"),
        }
        match &lines[3].item {
            CodexRolloutItem::EventMsg { payload } => {
                assert_eq!(payload.kind.as_deref(), Some("agent_message"));
                assert_eq!(payload.message.as_deref(), Some("Here is my response."));
            }
            other => panic!("Expected agent_message event, got {other:?}"),
        }
    }

    /// Test error tool result format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_error_tool_result() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        // Add a tool execution with error result
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({
                    "command": "cat /nonexistent/file.txt"
                }),
                result: AhToolResult::error(
                    "cat: /nonexistent/file.txt: No such file or directory",
                ),
                duration_ms: 5,
            },
            0,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Header + the call + its output
        assert_eq!(lines.len(), 3);

        match &lines[2].item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::FunctionCallOutput { output, .. },
            } => {
                assert!(
                    output.contains("No such file"),
                    "Output should contain error message"
                );
            }
            other => panic!("Expected function_call_output, got {other:?}"),
        }
    }

    /// Test injecting message into session with only header.
    #[test]
    #[serial_test::parallel(env)]
    fn test_inject_into_header_only_session() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let mut content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate header-only session");

        // Verify only header exists
        let content_str = content.as_str().expect("Should be valid UTF-8");
        assert_eq!(content_str.lines().count(), 1);

        writer
            .inject_message(&mut content, "First message")
            .expect("Should inject into header-only session");

        let content_str = content.as_str().expect("Should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(lines.len(), 3);

        let message: CodexRolloutLine = serde_json::from_str(lines[1]).expect("Should parse");
        match &message.item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::Message { role, .. },
            } => {
                assert_eq!(role, "user");
            }
            other => panic!("Expected a user message, got {other:?}"),
        }
    }

    /// Test trimming with fewer entries than requested.
    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_with_fewer_entries() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Create a file with header + 1 event
        let partial = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session");

        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.rollout.jsonl");
        std::fs::write(&temp_file, &partial.bytes).expect("Failed to write temp file");

        // Request trimming to 10 events (more than available)
        let trimmed = writer
            .trim_session_file(&temp_file, 10, &timeline)
            .expect("Should handle fewer entries gracefully");

        let trimmed_str = trimmed.as_str().expect("Should be valid UTF-8");
        let lines: Vec<&str> = trimmed_str.lines().collect();
        // Should get every line of the partial rollout: header + 2
        assert_eq!(lines.len(), 3);
    }

    /// Test trimming file that doesn't exist.
    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_nonexistent_file() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let result = writer.trim_session_file(
            Path::new("/nonexistent/path/session.rollout.jsonl"),
            5,
            &timeline,
        );

        assert!(result.is_err());
    }

    /// Test format_timestamp produces valid ISO 8601 format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_timestamp() {
        let now = Utc::now();
        let formatted = format_timestamp(now);

        // Should match pattern: YYYY-MM-DDTHH:MM:SS.mmmZ
        assert!(formatted.len() > 20);
        assert!(formatted.contains("T"));
        assert!(formatted.ends_with("Z"));

        // Should be parseable back
        let parsed = chrono::DateTime::parse_from_rfc3339(&formatted);
        assert!(
            parsed.is_ok(),
            "Timestamp should be valid RFC 3339: {}",
            formatted
        );
    }

    /// Test generate_call_id format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_call_id_format() {
        let call_id = generate_call_id();
        assert!(
            call_id.starts_with("call_"),
            "Call ID should start with 'call_'"
        );
        assert!(
            call_id.len() > 5,
            "Call ID should have content after prefix"
        );

        // Generate multiple to ensure uniqueness
        let call_id2 = generate_call_id();
        assert_ne!(call_id, call_id2, "Generated call IDs should be unique");
    }

    /// Test TerminalCommand mapping to a Bash function call.
    #[test]
    #[serial_test::parallel(env)]
    fn test_terminal_command_mapping() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        // Add a terminal command
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::TerminalCommand {
                command: "cargo".to_string(),
                args: vec!["test".to_string(), "--release".to_string()],
                exit_code: Some(0),
                stdout_bytes: 1024,
                stderr_bytes: 0,
            },
            0,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Header + the call + its output
        assert_eq!(lines.len(), 3);

        match &lines[1].item {
            CodexRolloutItem::ResponseItem {
                payload:
                    CodexResponseItem::FunctionCall {
                        name, arguments, ..
                    },
            } => {
                assert_eq!(name, "Bash");
                let args: serde_json::Value = serde_json::from_str(arguments).expect("JSON");
                assert_eq!(
                    args["command"], "cargo test --release",
                    "Command should include args"
                );
            }
            other => panic!("Expected a Bash function_call, got {other:?}"),
        }
        match &lines[2].item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::FunctionCallOutput { output, .. },
            } => assert_eq!(output, "exit code 0"),
            other => panic!("Expected function_call_output, got {other:?}"),
        }
        assert!(CodexSessionWriter::find_dangling_function_call_ids(&lines).is_empty());
    }

    /// Test CodexRolloutLine serialization roundtrip.
    #[test]
    #[serial_test::parallel(env)]
    fn test_rollout_line_serialization() {
        let lines = vec![
            CodexRolloutLine::new(CodexRolloutItem::SessionMeta {
                payload: CodexSessionMetaPayload {
                    meta: CodexMeta {
                        id: "test-123".to_string(),
                        timestamp: "2025-01-01T12:00:00.000Z".to_string(),
                        cwd: "/workspace".to_string(),
                        originator: "codex-cli".to_string(),
                        cli_version: "0.130.0".to_string(),
                        source: Some("cli".to_string()),
                        instructions: None,
                    },
                    git: Some(CodexGitState {
                        commit_hash: Some("abc123".to_string()),
                        branch: Some("main".to_string()),
                        repository_url: None,
                    }),
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::Message {
                payload: CodexMessagePayload {
                    role: "user".to_string(),
                    content: vec![CodexContentBlock::Text {
                        text: "Hello!".to_string(),
                    }],
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::LocalShellCall {
                payload: CodexLocalShellCallPayload {
                    call_id: "call_123".to_string(),
                    status: "completed".to_string(),
                    action: CodexShellAction {
                        command: "ls -la".to_string(),
                        cwd: Some("/tmp".to_string()),
                    },
                    output: Some("file1.txt".to_string()),
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::FunctionCall {
                payload: CodexFunctionCallPayload {
                    name: "read_file".to_string(),
                    arguments: r#"{"path": "test.txt"}"#.to_string(),
                    call_id: "call_456".to_string(),
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::EventMsg {
                payload: CodexEventMsgPayload {
                    message: Some("Session started".to_string()),
                    level: Some("info".to_string()),
                    ..CodexEventMsgPayload::default()
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::EventMsg {
                payload: CodexEventMsgPayload::with_message("user_message", "Hello!"),
            }),
            CodexRolloutLine::new(CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::Message {
                    role: "assistant".to_string(),
                    content: vec![CodexResponseContent::OutputText {
                        text: "Hi".to_string(),
                    }],
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::FunctionCallOutput {
                    call_id: "call_456".to_string(),
                    output: "ok".to_string(),
                },
            }),
        ];

        for line in &lines {
            let json = serde_json::to_string(line).expect("Failed to serialize");
            let deserialized: CodexRolloutLine =
                serde_json::from_str(&json).expect("Failed to deserialize");
            assert_eq!(line, &deserialized, "Roundtrip should preserve data");
        }
    }

    /// Test FileModification events are skipped (not represented in Codex format).
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_modification_events_skipped() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        // Add a file modification event
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::FileModification {
                path: PathBuf::from("/workspace/test.txt"),
                modification_type: ah_core::FileModificationType::Modified,
                bytes_changed: 100,
            },
            0,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Should only have the header (file modification is skipped)
        assert_eq!(
            lines.len(),
            1,
            "Should have only 1 line (header), file modification skipped"
        );
    }

    /// Test that find_dangling_function_call_ids detects unmatched FunctionCall items.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_dangling_function_call_ids() {
        let lines = vec![
            CodexRolloutLine::new(CodexRolloutItem::SessionMeta {
                payload: CodexSessionMetaPayload {
                    meta: CodexMeta {
                        id: "test".to_string(),
                        timestamp: "2025-01-01T00:00:00.000Z".to_string(),
                        cwd: "/workspace".to_string(),
                        originator: "codex-cli".to_string(),
                        cli_version: "0.130.0".to_string(),
                        source: None,
                        instructions: None,
                    },
                    git: None,
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::FunctionCall {
                payload: CodexFunctionCallPayload {
                    name: "Read".to_string(),
                    arguments: r#"{"file_path":"test.txt"}"#.to_string(),
                    call_id: "call_dangling123".to_string(),
                },
            }),
        ];

        let dangling = CodexSessionWriter::find_dangling_function_call_ids(&lines);
        assert_eq!(dangling.len(), 1);
        assert_eq!(dangling[0], "call_dangling123");
    }

    /// Test that matched FunctionCall/FunctionCallOutput pairs are not dangling.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_dangling_function_call_ids_matched() {
        let lines = vec![
            CodexRolloutLine::new(CodexRolloutItem::FunctionCall {
                payload: CodexFunctionCallPayload {
                    name: "Read".to_string(),
                    arguments: r#"{"file_path":"test.txt"}"#.to_string(),
                    call_id: "call_matched456".to_string(),
                },
            }),
            CodexRolloutLine::new(CodexRolloutItem::FunctionCallOutput {
                payload: CodexFunctionCallOutputPayload {
                    call_id: "call_matched456".to_string(),
                    output: "file contents".to_string(),
                },
            }),
        ];

        let dangling = CodexSessionWriter::find_dangling_function_call_ids(&lines);
        assert!(dangling.is_empty());
    }

    /// Test that completed FunctionCall generation does not fabricate an error output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_completed_function_call_does_not_synthesize_error_output() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        // Add a non-Bash tool execution (produces FunctionCall item)
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({"file_path": "test.txt"}),
                result: AhToolResult::success("file contents"),
                duration_ms: 10,
            },
            0,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse");

        assert_eq!(
            lines.len(),
            3,
            "completed FunctionCall generation should emit header + function_call + output"
        );
        assert!(
            matches!(
                &lines[1].item,
                CodexRolloutItem::ResponseItem {
                    payload: CodexResponseItem::FunctionCall { .. }
                }
            ),
            "completed tools should serialize as a function_call"
        );
        match &lines[2].item {
            CodexRolloutItem::ResponseItem {
                payload: CodexResponseItem::FunctionCallOutput { output, .. },
            } => {
                assert_eq!(output, "file contents");
            }
            other => panic!("Expected function_call_output item, got {:?}", other),
        }

        // Verify the compatibility helper can still identify an unmatched
        // FunctionCall when inspecting existing rollout lines.
        let dangling = CodexSessionWriter::find_dangling_function_call_ids(&lines);
        assert!(
            dangling.is_empty(),
            "generated FunctionCall has an output line"
        );
    }

    /// Test FunctionCallOutput serialization roundtrip.
    #[test]
    #[serial_test::parallel(env)]
    fn test_function_call_output_serialization() {
        let line = CodexRolloutLine::new(CodexRolloutItem::FunctionCallOutput {
            payload: CodexFunctionCallOutputPayload {
                call_id: "call_test123".to_string(),
                output: "Tool execution was interrupted".to_string(),
            },
        });

        let json = serde_json::to_string(&line).expect("Failed to serialize");
        let deserialized: CodexRolloutLine =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(line, deserialized);
    }
}
