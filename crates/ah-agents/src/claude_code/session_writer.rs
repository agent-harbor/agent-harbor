// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code session writer implementation.
//!
//! This module provides [`ClaudeCodeSessionWriter`] that generates session files
//! in the JSONL format used by Claude Code. The format features UUID-based threading
//! where each entry points to its parent via `parentUuid`, forming a linked list of
//! conversation entries.
//!
//! # Session File Structure
//!
//! Claude Code session files are stored at:
//! ```text
//! $CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl   (CLAUDE_CONFIG_DIR defaults to ~/.claude)
//! ```
//!
//! `<slug>` encodes the canonical working directory: every character other
//! than an ASCII letter or digit becomes `-`, e.g. `/home/user/my.project`
//! becomes `-home-user-my-project`. The exact rule, including the cap on long
//! paths, and the installer live in [`super::session_store`].
//!
//! Every entry carries a Claude Code `version`, and there is no placeholder
//! (`specs/Native-Session-Migration.md` R5, trap T10):
//!
//! - converters ([`ClaudeCodeSessionWriter::new`]) stamp the version they were
//!   given: the installed `claude --version` ([`super::installed_version`]) or
//!   an explicit `--target-version`;
//! - the time-travel forker ([`ClaudeCodeSessionWriter::for_forks`]) stamps
//!   the version recorded in the session it forks
//!   ([`SessionMetadata::agent_version`]), else the version of the Claude Code
//!   the fork launches, and refuses to write when neither is known.
//!
//! # Entry Types
//!
//! - **User messages**: `type: "user"` with `message.role: "user"` and string content
//! - **Assistant messages**: `type: "assistant"` with `message.role: "assistant"`,
//!   content array containing text blocks and/or tool_use blocks, and always a
//!   `message.model` (see [`SYNTHETIC_MODEL`])
//! - **Tool use**: Part of assistant message content as `{"type": "tool_use", "id": "toolu_...", ...}`
//! - **Tool result**: User message with content array containing `{"type": "tool_result", ...}`
//!
//! # References
//!
//! - Claude Code session format: Based on reverse engineering of Claude Code CLI session files
//! - UUID v4 specification: RFC 4122 (https://tools.ietf.org/html/rfc4122)

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionFileIdentity, SessionMetadata,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

/// MIME type for JSONL files.
const JSONL_MIME_TYPE: &str = "application/x-jsonlines";

/// File extension for Claude Code session files.
const FILE_EXTENSION: &str = "jsonl";

/// User type for external users (the default for Claude Code sessions).
const USER_TYPE_EXTERNAL: &str = "external";

/// The `message.model` stamped on an assistant record whose source names no
/// model (an AntiGravity transcript, for one, records none).
///
/// Every assistant record carries a `message.model`: Claude Code 2.1.195
/// hangs forever resuming a session in which an assistant record lacks one
/// (2.1.272 and 2.1.300 do not), and adding just the field fixes it. When the
/// source names a model, that model is kept; when it names none, this is the
/// value Claude Code itself stamps on the assistant messages it creates
/// without a model (its constant for them, compared against throughout its
/// bundle, e.g. `message.model === "<synthetic>"`). A real model name is
/// never invented. Claude Code leaves such records out of its token-usage and
/// served-model bookkeeping, which suits a converted turn: it carries no
/// usage, and no model of Claude Code's served it.
pub const SYNTHETIC_MODEL: &str = "<synthetic>";

/// The `message.model` for an assistant record: the source's model, else
/// [`SYNTHETIC_MODEL`]. An empty or blank model counts as none.
fn assistant_model(model: Option<String>) -> String {
    model
        .filter(|model| !model.trim().is_empty())
        .unwrap_or_else(|| SYNTHETIC_MODEL.to_string())
}

/// Claude Code session entry representing a single line in the JSONL file.
///
/// Each entry in a Claude Code session file contains these fields along with
/// a message payload. Entries are linked via UUID threading where each entry's
/// `parentUuid` points to the previous entry's `uuid`.
///
/// # Claude Code Format Details
///
/// The format is based on Claude Code CLI's internal session storage format.
/// Key characteristics:
/// - UUIDs are v4 format strings
/// - Timestamps are ISO 8601 with millisecond precision
/// - Content can be a string (for user messages) or array of blocks (for assistant)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSessionEntry {
    /// UUID of the parent entry (null for the first entry in a session).
    /// Forms a linked list structure for conversation threading.
    pub parent_uuid: Option<String>,

    /// Whether this entry is part of a side conversation (branch from main).
    /// Typically false for linear conversations.
    #[serde(default)]
    pub is_sidechain: bool,

    /// Type of user making the request ("external" for CLI users).
    #[serde(default)]
    pub user_type: String,

    /// Current working directory at the time of this entry.
    #[serde(default)]
    pub cwd: String,

    /// Unique session identifier.
    #[serde(default)]
    pub session_id: String,

    /// Claude Code version string.
    #[serde(default)]
    pub version: String,

    /// Git branch active at the time of this entry (if in a git repository).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,

    /// Entry type: "user" for user messages, "assistant" for agent responses.
    #[serde(rename = "type", default)]
    pub entry_type: String,

    /// The message payload containing role and content.
    #[serde(default)]
    pub message: ClaudeMessage,

    /// Unique identifier for this entry.
    #[serde(default)]
    pub uuid: String,

    /// ISO 8601 timestamp with millisecond precision.
    #[serde(default)]
    pub timestamp: String,

    /// Tool use result data (for entries that are tool results).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_result: Option<serde_json::Value>,

    /// Request ID for tracking API requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,

    /// The payload of an `attachment` record (`{"type": ..., ...}`): context
    /// Claude Code attaches to the thread, such as a prompt queued while a
    /// turn ran (`queued_command`). Absent from the messages this writer
    /// writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<serde_json::Value>,
}

impl ClaudeSessionEntry {
    /// Create a new user message entry.
    ///
    /// # Arguments
    ///
    /// * `content` - The user's message text
    /// * `session_id` - The session identifier
    /// * `cwd` - Current working directory
    /// * `version` - Claude Code version string
    /// * `git_branch` - Optional git branch name
    /// * `parent_uuid` - UUID of the parent entry (None for first entry)
    ///
    /// # Returns
    ///
    /// A new `ClaudeSessionEntry` configured as a user message.
    pub fn user_message(
        content: String,
        session_id: String,
        cwd: String,
        version: String,
        git_branch: Option<String>,
        parent_uuid: Option<String>,
    ) -> Self {
        Self {
            parent_uuid,
            is_sidechain: false,
            user_type: USER_TYPE_EXTERNAL.to_string(),
            cwd,
            session_id,
            version,
            git_branch,
            entry_type: "user".to_string(),
            message: ClaudeMessage {
                role: "user".to_string(),
                content: ClaudeContent::Text(content),
                id: None,
                message_type: None,
                model: None,
            },
            uuid: Uuid::new_v4().to_string(),
            timestamp: format_timestamp(Utc::now()),
            tool_use_result: None,
            request_id: None,
            attachment: None,
        }
    }

    /// Create a new assistant message entry with text content.
    ///
    /// # Arguments
    ///
    /// * `content` - The assistant's message text
    /// * `session_id` - The session identifier
    /// * `cwd` - Current working directory
    /// * `version` - Claude Code version string
    /// * `git_branch` - Optional git branch name
    /// * `parent_uuid` - UUID of the parent entry
    /// * `model` - The source's model identifier; `None` (or blank) stamps
    ///   [`SYNTHETIC_MODEL`], so `message.model` is always present
    ///
    /// # Returns
    ///
    /// A new `ClaudeSessionEntry` configured as an assistant message.
    pub fn assistant_message(
        content: String,
        session_id: String,
        cwd: String,
        version: String,
        git_branch: Option<String>,
        parent_uuid: Option<String>,
        model: Option<String>,
    ) -> Self {
        Self {
            parent_uuid,
            is_sidechain: false,
            user_type: USER_TYPE_EXTERNAL.to_string(),
            cwd,
            session_id,
            version,
            git_branch,
            entry_type: "assistant".to_string(),
            message: ClaudeMessage {
                role: "assistant".to_string(),
                content: ClaudeContent::Blocks(vec![ClaudeContentBlock::Text { text: content }]),
                id: Some(format!("msg_{}", Uuid::new_v4())),
                message_type: Some("message".to_string()),
                model: Some(assistant_model(model)),
            },
            uuid: Uuid::new_v4().to_string(),
            timestamp: format_timestamp(Utc::now()),
            tool_use_result: None,
            request_id: None,
            attachment: None,
        }
    }

    /// Create an assistant message entry with a tool_use block.
    ///
    /// # Arguments
    ///
    /// * `tool_name` - Name of the tool being used
    /// * `tool_id` - Unique identifier for this tool use (typically "toolu_...")
    /// * `input` - Tool input arguments as JSON
    /// * `session_id` - The session identifier
    /// * `cwd` - Current working directory
    /// * `version` - Claude Code version string
    /// * `git_branch` - Optional git branch name
    /// * `parent_uuid` - UUID of the parent entry
    /// * `model` - The source's model identifier; `None` (or blank) stamps
    ///   [`SYNTHETIC_MODEL`], so `message.model` is always present
    ///
    /// # Returns
    ///
    /// A new `ClaudeSessionEntry` configured as an assistant message with tool use.
    #[allow(clippy::too_many_arguments)]
    pub fn tool_use(
        tool_name: String,
        tool_id: String,
        input: serde_json::Value,
        session_id: String,
        cwd: String,
        version: String,
        git_branch: Option<String>,
        parent_uuid: Option<String>,
        model: Option<String>,
    ) -> Self {
        Self {
            parent_uuid,
            is_sidechain: false,
            user_type: USER_TYPE_EXTERNAL.to_string(),
            cwd,
            session_id,
            version,
            git_branch,
            entry_type: "assistant".to_string(),
            message: ClaudeMessage {
                role: "assistant".to_string(),
                content: ClaudeContent::Blocks(vec![ClaudeContentBlock::ToolUse {
                    id: tool_id,
                    name: tool_name,
                    input,
                }]),
                id: Some(format!("msg_{}", Uuid::new_v4())),
                message_type: Some("message".to_string()),
                model: Some(assistant_model(model)),
            },
            uuid: Uuid::new_v4().to_string(),
            timestamp: format_timestamp(Utc::now()),
            tool_use_result: None,
            request_id: None,
            attachment: None,
        }
    }

    /// Create a user message entry containing a tool result.
    ///
    /// # Arguments
    ///
    /// * `tool_use_id` - ID of the tool_use this result corresponds to
    /// * `content` - The tool result content
    /// * `is_error` - Whether the tool execution resulted in an error
    /// * `session_id` - The session identifier
    /// * `cwd` - Current working directory
    /// * `version` - Claude Code version string
    /// * `git_branch` - Optional git branch name
    /// * `parent_uuid` - UUID of the parent entry (should be the tool_use entry)
    ///
    /// # Returns
    ///
    /// A new `ClaudeSessionEntry` configured as a tool result.
    #[allow(clippy::too_many_arguments)]
    pub fn tool_result(
        tool_use_id: String,
        content: String,
        is_error: bool,
        session_id: String,
        cwd: String,
        version: String,
        git_branch: Option<String>,
        parent_uuid: Option<String>,
    ) -> Self {
        Self {
            parent_uuid,
            is_sidechain: false,
            user_type: USER_TYPE_EXTERNAL.to_string(),
            cwd,
            session_id,
            version,
            git_branch,
            entry_type: "user".to_string(),
            message: ClaudeMessage {
                role: "user".to_string(),
                content: ClaudeContent::Blocks(vec![ClaudeContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                }]),
                id: None,
                message_type: None,
                model: None,
            },
            uuid: Uuid::new_v4().to_string(),
            timestamp: format_timestamp(Utc::now()),
            tool_use_result: None,
            request_id: None,
            attachment: None,
        }
    }
}

/// Message payload in a Claude session entry.
///
/// Contains the role (user/assistant), content, and optional metadata
/// for API-level tracking.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ClaudeMessage {
    /// Message role: "user" or "assistant"
    pub role: String,

    /// Message content (string for user messages, array for assistant)
    pub content: ClaudeContent,

    /// Message ID for assistant messages (format: "msg_<uuid>")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    /// Message type for assistant messages ("message")
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "type")]
    pub message_type: Option<String>,

    /// Model identifier for assistant messages. The writer always sets it on
    /// the assistant records it creates ([`SYNTHETIC_MODEL`] when the source
    /// names none); it stays optional for the records it reads back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Content of a Claude message.
///
/// Can be either a simple text string (for user messages) or an array
/// of content blocks (for assistant messages with tool use).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ClaudeContent {
    /// Simple text content (typically for user messages)
    Text(String),

    /// Array of content blocks (for assistant messages)
    Blocks(Vec<ClaudeContentBlock>),
}

impl Default for ClaudeContent {
    fn default() -> Self {
        Self::Blocks(Vec::new())
    }
}

/// Individual content block within a Claude message.
///
/// Used in assistant messages to represent text, tool use, or tool results.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type")]
pub enum ClaudeContentBlock {
    /// Text content block
    #[serde(rename = "text")]
    Text {
        /// The text content
        text: String,
    },

    /// Tool use block indicating the assistant wants to use a tool
    #[serde(rename = "tool_use")]
    ToolUse {
        /// Unique identifier for this tool use (format: "toolu_<id>")
        id: String,
        /// Name of the tool to use
        name: String,
        /// Tool input arguments as JSON
        input: serde_json::Value,
    },

    /// Tool result block containing the result of a tool execution
    #[serde(rename = "tool_result")]
    ToolResult {
        /// ID of the corresponding tool_use block
        tool_use_id: String,
        /// Result content (output or error message)
        #[serde(deserialize_with = "deserialize_claude_tool_result_content")]
        content: String,
        /// Whether the tool execution resulted in an error
        #[serde(default)]
        is_error: bool,
    },

    /// The model's extended thinking. Claude Code 2.1 writes most of these
    /// with an empty `thinking` (the text redacted, only its `signature`
    /// kept); a reader converts only a non-empty one. Both fields default so
    /// that an unexpected shape never makes the whole record unparsable.
    #[serde(rename = "thinking")]
    Thinking {
        /// The thinking text; empty when redacted.
        #[serde(default)]
        thinking: String,
        /// The provider's signature over the thinking, kept for a resume.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },

    /// Claude Code can add provider-specific bookkeeping blocks. They are not
    /// conversation evidence for AHR agreement, but they must not make current
    /// production session files unparsable.
    #[serde(other)]
    Unknown,
}

fn deserialize_claude_tool_result_content<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(claude_content_value_to_text(&value))
}

fn claude_content_value_to_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .map(claude_content_value_to_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        serde_json::Value::Object(object) => object
            .get("text")
            .or_else(|| object.get("content"))
            .map(claude_content_value_to_text)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| value.to_string()),
        _ => value.to_string(),
    }
}

/// Format a DateTime<Utc> as an ISO 8601 timestamp string with millisecond precision.
///
/// Claude Code uses this format for all timestamps in session files.
fn format_timestamp(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Encode a project path for use in Claude Code's session storage directory.
///
/// Claude Code encodes project paths by replacing `/` with `-` for use in
/// directory names. For example, `/home/user/project` becomes `-home-user-project`.
///
/// # Arguments
///
/// * `path` - The project path to encode
///
/// # Returns
///
/// The encoded path string suitable for use in a directory name.
fn encode_project_path(path: &Path) -> String {
    // Claude Code's `A.replace(/[^a-zA-Z0-9]/g, "-")`, capped at 200
    // characters plus a hash; one implementation for the whole workspace.
    super::session_store::claude_project_slug(path)
}

/// Generate a tool use ID in the Claude format.
///
/// Claude Code uses IDs in the format "toolu_<random_alphanumeric>".
fn generate_tool_id() -> String {
    let uuid = Uuid::new_v4();
    // Use the first 24 characters of the UUID hex without hyphens
    let hex = uuid.as_simple().to_string();
    format!("toolu_{}", &hex[..24])
}

/// The id a regenerated `tool_use` block takes for the call `event_id`
/// names: that id itself when it is a Claude Code tool-use id not yet used in
/// this file, else a fresh one ([`generate_tool_id`]).
///
/// A timeline reconstructed from a session's recorded history names each tool
/// call by the id the agent gave it. Keeping it makes the resumed conversation
/// the one the agent had, block for block, rather than a copy with new ids: a
/// provider that recognises its own earlier answers, or a prompt cache keyed
/// on the conversation's bytes, sees the same turns. Any other event id (an
/// `ahr-<n>` position, a command-trace id, another agent's call id) is not a
/// Claude Code id and gets a fresh one. The Messages API requires a tool-use id
/// to match `^[a-zA-Z0-9_-]+$`
/// (<https://docs.anthropic.com/en/api/messages>), which the check below
/// keeps.
fn tool_id_for_event(event_id: &str, used: &mut std::collections::HashSet<String>) -> String {
    let recorded = event_id.strip_prefix("toolu_").is_some_and(|rest| {
        !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    });
    let id = if recorded && !used.contains(event_id) {
        event_id.to_string()
    } else {
        generate_tool_id()
    };
    used.insert(id.clone());
    id
}

/// Claude Code session writer implementation.
///
/// This writer generates session files in the JSONL format used by Claude Code,
/// with proper UUID threading where each entry's `parentUuid` points to the
/// previous entry's `uuid`.
///
/// # Thread Safety
///
/// This type is `Send + Sync` and can be safely shared across threads.
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::claude_code::ClaudeCodeSessionWriter;
/// use ah_core::{AgentSessionWriter, AgentType};
///
/// let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
/// assert_eq!(writer.agent_type(), AgentType::ClaudeCode);
/// assert_eq!(writer.file_extension(), "jsonl");
/// ```
#[derive(Debug, Clone)]
pub struct ClaudeCodeSessionWriter {
    /// Where the `version` stamped on every entry comes from.
    version: VersionStamp,
}

/// Where a [`ClaudeCodeSessionWriter`] gets the Claude Code `version` it
/// stamps. There is deliberately no default version.
#[derive(Debug, Clone)]
enum VersionStamp {
    /// A version the caller resolved (`--target-version`, or the installed
    /// `claude --version` the CLI probed).
    Fixed(String),
    /// A fork: the forked session's recorded version, else the installed
    /// Claude Code's.
    Inherited(Arc<InstalledVersion>),
}

/// A function that reports the installed Claude Code version.
type InstalledVersionProbe = dyn Fn() -> Result<String, String> + Send + Sync;

/// The installed Claude Code version, asked for at most once successfully per
/// writer, and only when a forked session records no version of its own. A
/// failed probe is not cached, so a fork after `claude` is installed works.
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
    /// The version for a session whose metadata is `metadata` (`None` when
    /// the writer has no metadata, as when a message is injected into an
    /// empty session).
    fn resolve(&self, metadata: Option<&SessionMetadata>) -> AhResult<String> {
        match self {
            Self::Fixed(version) => Ok(version.clone()),
            Self::Inherited(installed) => {
                if let Some(recorded) = metadata
                    .and_then(|metadata| metadata.agent_version.as_deref())
                    .map(str::trim)
                    .filter(|version| !version.is_empty())
                {
                    return Ok(recorded.to_string());
                }
                installed.get().map_err(|cause| {
                    ah_core::Error::agent_version_unknown(format!(
                        "cannot stamp a Claude Code version on the forked session: the session \
                         being forked records none, and the installed Claude Code version is \
                         unknown ({cause})"
                    ))
                })
            }
        }
    }
}

impl ClaudeCodeSessionWriter {
    /// Append the user turn `message` to `session_content`, threaded after
    /// its last entry and stamped with that entry's version and branch.
    ///
    /// The turn names `session` when it is given: the session the content is
    /// written as, which the forker allocated (`inject_message_for`).
    /// Without it, the turn continues the session the last entry names; and
    /// an empty session injected into without an identity has none to
    /// continue, so it gets a fresh session ID and the directory `.`. With no
    /// entry, the version is the writer's (a fork's comes from the installed
    /// Claude Code, since there is no forked entry to read it from).
    fn append_user_turn(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
        session: Option<SessionFileIdentity<'_>>,
    ) -> AhResult<()> {
        // Parse existing entries to get the last UUID for threading
        let existing_entries = self.parse_jsonl(&session_content.bytes).map_err(|e| {
            ah_core::Error::generic(format!("Failed to parse session content: {}", e))
        })?;
        let last = existing_entries.last();

        let (parent_uuid, version, git_branch) = match last {
            Some(e) => (
                Some(e.uuid.clone()),
                e.version.clone(),
                e.git_branch.clone(),
            ),
            None => (None, self.version.resolve(None)?, None),
        };
        let (session_id, cwd) = match (session, last) {
            (Some(session), _) => (
                session.session_id.to_string(),
                session.cwd.to_string_lossy().into_owned(),
            ),
            (None, Some(e)) => (e.session_id.clone(), e.cwd.clone()),
            (None, None) => (Uuid::new_v4().to_string(), ".".to_string()),
        };

        // Create a user message entry
        let entry = ClaudeSessionEntry::user_message(
            message.to_string(),
            session_id,
            cwd,
            version,
            git_branch,
            parent_uuid,
        );

        // Serialize the entry
        let entry_json = serde_json::to_string(&entry).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize user message: {}", e))
        })?;

        // Append to the content (with newline)
        session_content.bytes.extend_from_slice(entry_json.as_bytes());
        session_content.bytes.push(b'\n');

        // Update the checksum
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);

        Ok(())
    }

    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]): it skips thinking (it
    /// is not stored in a session file) and the observed side effects that map to no session
    /// entry.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::Thinking,
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
        WriterLoss::DanglingToolCall,
    ];

    /// How this writer handles a dangling tool call (`ToolResult::no_result`):
    /// it drops it, as Claude Code itself drops a `tool_use` without a
    /// `tool_result` on resume (the registry's `DropDanglingCall`, observed
    /// on Claude Code 2.1.77 with the real binary and a mocked LLM). It never
    /// writes a result the tool did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling = DanglingCallHandling::Dropped;

    /// Create a new Claude Code session writer.
    ///
    /// # Arguments
    ///
    /// * `version` - Claude Code version string to include in session entries
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_agents::claude_code::ClaudeCodeSessionWriter;
    ///
    /// let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    /// ```
    pub fn new(version: String) -> Self {
        Self {
            version: VersionStamp::Fixed(version),
        }
    }

    /// The writer the time-travel forker registers
    /// ([`crate::register_production_session_writers`]).
    ///
    /// A fork continues an existing Claude Code session, so each generated
    /// file is stamped with the version that session recorded
    /// ([`SessionMetadata::agent_version`]). When it recorded none, the file
    /// is stamped with the version of the Claude Code the fork launches (the
    /// binary `ClaudeAgent` resolves: `AH_CLAUDE_BINARY`, a user-local
    /// install, then `PATH`), which is the one that reads it. When that cannot
    /// be determined either, generating fails with an error saying so; no
    /// placeholder is ever stamped (`specs/Native-Session-Migration.md` R5).
    pub fn for_forks() -> Self {
        Self::for_forks_with_installed_version(|| {
            super::installed_version::launch_claude_version_blocking()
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

    /// Serialize session entries to JSONL bytes.
    ///
    /// # Arguments
    ///
    /// * `entries` - Iterator of session entries to serialize
    ///
    /// # Returns
    ///
    /// A vector of bytes containing the JSONL content.
    fn entries_to_jsonl<'a>(
        &self,
        entries: impl Iterator<Item = &'a ClaudeSessionEntry>,
    ) -> std::result::Result<Vec<u8>, serde_json::Error> {
        let mut bytes = Vec::new();

        for entry in entries {
            let json = serde_json::to_string(entry)?;
            bytes.extend_from_slice(json.as_bytes());
            bytes.push(b'\n');
        }

        Ok(bytes)
    }

    /// Parse a JSONL file into session entries.
    ///
    /// # Arguments
    ///
    /// * `content` - The JSONL content as a byte slice
    ///
    /// # Returns
    ///
    /// A vector of session entries parsed from the content.
    fn parse_jsonl(
        &self,
        content: &[u8],
    ) -> std::result::Result<Vec<ClaudeSessionEntry>, anyhow::Error> {
        let reader = BufReader::new(content);
        let mut entries = Vec::new();

        for (line_num, line_result) in reader.lines().enumerate() {
            let line = line_result?;
            if line.trim().is_empty() {
                continue;
            }

            // Accept existing Claude Code files that include a file-history-snapshot line.
            // The writer does not generate this pseudo-entry because resume consumers
            // expect every generated JSONL line to be a conversation entry.
            if line.contains("\"file-history-snapshot\"") {
                continue;
            }

            let entry: ClaudeSessionEntry = serde_json::from_str(&line).map_err(|e| {
                anyhow::anyhow!("Failed to parse JSONL line {}: {}", line_num + 1, e)
            })?;
            entries.push(entry);
        }

        Ok(entries)
    }

    /// Convert observed events to Claude session entries with proper UUID threading.
    ///
    /// This method handles the conversion of observed events to Claude Code session
    /// format, maintaining proper parent-child UUID relationships:
    /// - First entry has `parentUuid: null`
    /// - Subsequent entries point to the previous entry's UUID
    /// - Tool results point to their corresponding tool_use entry
    ///
    /// # Arguments
    ///
    /// * `timeline` - The event timeline to convert
    /// * `up_to_event_index` - Convert events up to (but not including) this index
    /// * `session_metadata` - Session metadata for entry fields
    ///
    /// # Returns
    ///
    /// A vector of Claude session entries with proper UUID threading.
    fn events_to_entries(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
        version: &str,
    ) -> Vec<ClaudeSessionEntry> {
        let mut entries: Vec<ClaudeSessionEntry> = Vec::new();
        let mut tool_ids = std::collections::HashSet::new();

        for event in timeline.events.iter().take(up_to_event_index) {
            let parent_uuid = entries.last().map(|e| e.uuid.clone());
            let session_id = session_metadata.session_id.clone();
            let cwd = session_metadata.cwd.to_string_lossy().to_string();
            let version = version.to_string();
            let git_branch = session_metadata.git_branch.clone();
            let model = session_metadata.model.clone();

            match &event.kind {
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    // Skip thinking messages for session reconstruction
                    // (they are typically not stored in session files)
                    if *is_thinking {
                        continue;
                    }

                    let entry = ClaudeSessionEntry::assistant_message(
                        content.clone(),
                        session_id,
                        cwd,
                        version,
                        git_branch,
                        parent_uuid,
                        model,
                    );
                    entries.push(entry);
                }

                ObservedEventKind::UserMessage { content } => {
                    let entry = ClaudeSessionEntry::user_message(
                        content.clone(),
                        session_id,
                        cwd,
                        version,
                        git_branch,
                        parent_uuid,
                    );
                    entries.push(entry);
                }

                // A dangling call is dropped (`Self::DANGLING_TOOL_CALLS`).
                ObservedEventKind::ToolExecution { result, .. } if result.is_no_result() => {
                    continue;
                }

                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    // Create tool_use entry (assistant message), under the
                    // call's own id when the timeline recorded one.
                    let tool_id = tool_id_for_event(&event.id, &mut tool_ids);
                    let tool_use_entry = ClaudeSessionEntry::tool_use(
                        tool_name.clone(),
                        tool_id.clone(),
                        args.clone(),
                        session_id.clone(),
                        cwd.clone(),
                        version.clone(),
                        git_branch.clone(),
                        parent_uuid,
                        model.clone(),
                    );
                    let tool_use_uuid = tool_use_entry.uuid.clone();
                    entries.push(tool_use_entry);

                    // Create tool_result entry (user message) with parentUuid pointing to tool_use
                    let tool_result_entry = ClaudeSessionEntry::tool_result(
                        tool_id,
                        result.content.clone(),
                        result.is_error,
                        session_id,
                        cwd,
                        version,
                        git_branch,
                        Some(tool_use_uuid),
                    );
                    entries.push(tool_result_entry);
                }

                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {
                    // These event types don't directly map to Claude session entries
                    // They are typically observed as side effects of tool executions
                    // or session-level metadata handled elsewhere
                    continue;
                }
            }
        }

        // Synthesize error results for dangling tool_use blocks.
        // A tool_use is "dangling" if no subsequent tool_result entry references
        // its ID. This can happen when a recording is interrupted mid-tool-execution.
        let dangling_tool_ids = Self::find_dangling_tool_use_ids(&entries);
        if !dangling_tool_ids.is_empty() {
            let last_uuid = entries.last().map(|e| e.uuid.clone());
            let session_id = session_metadata.session_id.clone();
            let cwd = session_metadata.cwd.to_string_lossy().to_string();
            let version = version.to_string();
            let git_branch = session_metadata.git_branch.clone();

            for (i, tool_id) in dangling_tool_ids.into_iter().enumerate() {
                let parent = if i == 0 {
                    last_uuid.clone()
                } else {
                    entries.last().map(|e| e.uuid.clone())
                };
                let entry = ClaudeSessionEntry::tool_result(
                    tool_id,
                    "Tool execution was interrupted".to_string(),
                    true,
                    session_id.clone(),
                    cwd.clone(),
                    version.clone(),
                    git_branch.clone(),
                    parent,
                );
                entries.push(entry);
            }
        }

        entries
    }

    /// Find tool_use IDs that have no matching tool_result entry.
    fn find_dangling_tool_use_ids(entries: &[ClaudeSessionEntry]) -> Vec<String> {
        let mut tool_use_ids: Vec<String> = Vec::new();
        let mut tool_result_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        for entry in entries {
            if let ClaudeContent::Blocks(blocks) = &entry.message.content {
                for block in blocks {
                    match block {
                        ClaudeContentBlock::ToolUse { id, .. } => {
                            tool_use_ids.push(id.clone());
                        }
                        ClaudeContentBlock::ToolResult { tool_use_id, .. } => {
                            tool_result_ids.insert(tool_use_id.clone());
                        }
                        _ => {}
                    }
                }
            }
        }

        tool_use_ids.into_iter().filter(|id| !tool_result_ids.contains(id)).collect()
    }

    /// Count JSONL session entries emitted for a timeline event prefix.
    ///
    /// Claude Code session entries are not a one-to-one projection of observed events:
    /// a tool execution is serialized as an assistant `tool_use` entry followed by a
    /// user `tool_result` entry, while thinking and side-effect events are omitted.
    /// Trimming by event index must preserve those structural groups.
    fn entry_count_for_event_boundary(
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
    ) -> usize {
        timeline
            .events
            .iter()
            .take(up_to_event_index)
            .map(|event| match &event.kind {
                ObservedEventKind::AgentMessage { is_thinking, .. } => {
                    if *is_thinking {
                        0
                    } else {
                        1
                    }
                }
                ObservedEventKind::UserMessage { .. } => 1,
                ObservedEventKind::ToolExecution { result, .. } if result.is_no_result() => 0,
                ObservedEventKind::ToolExecution { .. } => 2,
                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => 0,
            })
            .sum()
    }
}

impl AgentSessionWriter for ClaudeCodeSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::ClaudeCode
    }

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

        // Every entry carries the same version (see `VersionStamp`).
        let version = self.version.resolve(Some(session_metadata))?;
        let entries =
            self.events_to_entries(timeline, up_to_event_index, session_metadata, &version);

        // Serialize to JSONL
        let bytes = self.entries_to_jsonl(entries.iter()).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize session entries: {}", e))
        })?;

        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSONL_MIME_TYPE,
        ))
    }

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

        // Parse the JSONL content
        let entries = self.parse_jsonl(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        let expected_entry_count =
            Self::entry_count_for_event_boundary(timeline, up_to_event_index);
        let actual_count = std::cmp::min(expected_entry_count, entries.len());

        // Trim to the specified event boundary
        let trimmed_entries: Vec<&ClaudeSessionEntry> = entries.iter().take(actual_count).collect();

        // Serialize back to JSONL
        let bytes = self.entries_to_jsonl(trimmed_entries.into_iter()).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize trimmed session: {}", e))
        })?;

        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSONL_MIME_TYPE,
        ))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        self.append_user_turn(session_content, message, None)
    }

    /// Every entry names the session it belongs to and the directory it runs
    /// in, so the injected turn names `session`, the fork the forker
    /// allocated, even when there is no entry yet to take them from (a fork
    /// at the first event).
    fn inject_message_for(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
        session: SessionFileIdentity<'_>,
    ) -> AhResult<()> {
        self.append_user_turn(session_content, message, Some(session))
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, project_path: &Path) -> PathBuf {
        // Claude Code stores sessions at: ~/.claude/projects/<encoded-path>/
        let home = dirs_home();
        let encoded_path = encode_project_path(project_path);
        home.join(".claude").join("projects").join(encoded_path)
    }
}

/// Get the user's home directory.
///
/// Falls back to /tmp if home directory cannot be determined.
fn dirs_home() -> PathBuf {
    // Try to get home directory from environment
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ObservedEventKind, ToolResult as AhToolResult};
    use std::path::PathBuf;

    /// Helper to create a test timeline with sample events.
    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "test-session-001".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_git_branch("main")
        .with_model("claude-3-opus-20240229");

        let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

        // Add an agent message event
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll help you with that task.".to_string(),
                is_thinking: false,
            },
            0,
        ));

        // Add a tool execution event
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({"file_path": "/home/user/project/src/main.rs"}),
                result: AhToolResult::success("fn main() {\n    println!(\"Hello, world!\");\n}"),
                duration_ms: 15,
            },
            100,
        ));

        // Add another agent message
        timeline.push_event(ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I found the main function in your code.".to_string(),
                is_thinking: false,
            },
            200,
        ));

        timeline
    }

    /// Test that generated sessions have correct parent-child UUID links.
    ///
    /// This verifies:
    /// 1. First entry has parentUuid: null
    /// 2. Each subsequent entry's parentUuid points to the previous entry's uuid
    /// 3. Tool result's parentUuid points to the tool_use entry
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_session_uuid_threading() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        // Generate session file with all events
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        // Parse the entries
        let entries = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Verify we have entries (agent message, tool_use, tool_result, agent message)
        assert_eq!(entries.len(), 4, "Should have 4 entries");

        // First entry should have no parent
        assert!(
            entries[0].parent_uuid.is_none(),
            "First entry should have no parent UUID"
        );

        // Second entry (tool_use) should point to first entry
        assert_eq!(
            entries[1].parent_uuid,
            Some(entries[0].uuid.clone()),
            "Tool use entry should point to previous entry"
        );

        // Third entry (tool_result) should point to tool_use entry
        assert_eq!(
            entries[2].parent_uuid,
            Some(entries[1].uuid.clone()),
            "Tool result entry should point to tool_use entry"
        );

        // Fourth entry should point to tool_result
        assert_eq!(
            entries[3].parent_uuid,
            Some(entries[2].uuid.clone()),
            "Fourth entry should point to previous entry"
        );

        // Verify UUID format (should be valid UUIDs)
        for entry in &entries {
            assert!(
                Uuid::parse_str(&entry.uuid).is_ok(),
                "Entry UUID should be valid: {}",
                entry.uuid
            );
        }
    }

    /// Test that tool_use entries match Claude Code format.
    ///
    /// Verifies:
    /// 1. Entry type is "assistant"
    /// 2. Message role is "assistant"
    /// 3. Content is an array with a tool_use block
    /// 4. Tool use has correct id, name, and input fields
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_session_tool_use_format() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let entries = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Find the tool_use entry (second entry)
        let tool_use_entry = &entries[1];

        // Verify entry type
        assert_eq!(
            tool_use_entry.entry_type, "assistant",
            "Tool use entry should be 'assistant' type"
        );

        // Verify message role
        assert_eq!(
            tool_use_entry.message.role, "assistant",
            "Tool use message role should be 'assistant'"
        );

        // Verify content is blocks array with tool_use
        match &tool_use_entry.message.content {
            ClaudeContent::Blocks(blocks) => {
                assert_eq!(blocks.len(), 1, "Should have one content block");
                match &blocks[0] {
                    ClaudeContentBlock::ToolUse { id, name, input } => {
                        assert!(
                            id.starts_with("toolu_"),
                            "Tool ID should start with 'toolu_'"
                        );
                        assert_eq!(name, "Read", "Tool name should match");
                        assert!(
                            input.get("file_path").is_some(),
                            "Input should contain file_path"
                        );
                    }
                    _ => panic!("Expected ToolUse block, got {:?}", blocks[0]),
                }
            }
            ClaudeContent::Text(_) => {
                panic!("Expected Blocks content for tool use, got Text")
            }
        }

        // Verify message metadata
        assert!(
            tool_use_entry.message.id.is_some(),
            "Tool use should have message ID"
        );
        assert!(
            tool_use_entry.message.id.as_ref().unwrap().starts_with("msg_"),
            "Message ID should start with 'msg_'"
        );
        assert_eq!(
            tool_use_entry.message.message_type,
            Some("message".to_string()),
            "Message type should be 'message'"
        );
    }

    /// Test that tool_result entries match Claude Code format.
    ///
    /// Verifies:
    /// 1. Entry type is "user"
    /// 2. Message role is "user"
    /// 3. Content is an array with a tool_result block
    /// 4. Tool result has correct tool_use_id, content, and is_error fields
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_session_tool_result_format() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let entries = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Find the tool_result entry (third entry)
        let tool_result_entry = &entries[2];

        // Verify entry type
        assert_eq!(
            tool_result_entry.entry_type, "user",
            "Tool result entry should be 'user' type"
        );

        // Verify message role
        assert_eq!(
            tool_result_entry.message.role, "user",
            "Tool result message role should be 'user'"
        );

        // Verify content is blocks array with tool_result
        match &tool_result_entry.message.content {
            ClaudeContent::Blocks(blocks) => {
                assert_eq!(blocks.len(), 1, "Should have one content block");
                match &blocks[0] {
                    ClaudeContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        assert!(
                            tool_use_id.starts_with("toolu_"),
                            "Tool use ID should start with 'toolu_'"
                        );
                        assert!(
                            content.contains("fn main()"),
                            "Content should contain file contents"
                        );
                        assert!(!is_error, "Should not be an error");
                    }
                    _ => panic!("Expected ToolResult block, got {:?}", blocks[0]),
                }
            }
            ClaudeContent::Text(_) => {
                panic!("Expected Blocks content for tool result, got Text")
            }
        }

        // Verify tool_use_id matches the tool_use entry
        let tool_use_entry = &entries[1];
        if let ClaudeContent::Blocks(tool_blocks) = &tool_use_entry.message.content {
            if let ClaudeContentBlock::ToolUse { id, .. } = &tool_blocks[0] {
                if let ClaudeContent::Blocks(result_blocks) = &tool_result_entry.message.content {
                    if let ClaudeContentBlock::ToolResult { tool_use_id, .. } = &result_blocks[0] {
                        assert_eq!(
                            tool_use_id, id,
                            "Tool result should reference the correct tool_use ID"
                        );
                    }
                }
            }
        }
    }

    /// Test that ClaudeCodeSessionWriter generates valid session files.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_code_session_writer_generation() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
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
        let lines: Vec<&str> = content_str.lines().collect();

        // Every generated line should be a valid session entry.
        assert!(!lines.is_empty(), "Content should have at least one line");
        for (i, line) in lines.iter().enumerate() {
            let parsed: serde_json::Result<ClaudeSessionEntry> = serde_json::from_str(line);
            assert!(
                parsed.is_ok(),
                "Line {} should be valid JSON: {}",
                i + 1,
                line
            );
        }
    }

    /// Test trimming to event index works correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_session_writer_trim_to_event() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        // Generate full session first
        let full_content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate full session file");

        // Write to a temp file
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.jsonl");
        std::fs::write(&temp_file, &full_content.bytes).expect("Failed to write temp file");

        // Trim to the first 2 observed events. The second event is a tool
        // execution, so the boundary keeps its tool_use and tool_result pair.
        let trimmed = writer
            .trim_session_file(&temp_file, 2, &timeline)
            .expect("Failed to trim session file");

        // Verify trimmed content
        let trimmed_str = trimmed.as_str().expect("Trimmed content should be valid UTF-8");
        let lines: Vec<&str> = trimmed_str.lines().collect();
        assert_eq!(lines.len(), 3, "Should have 3 entries after trimming");

        // Verify checksum is valid
        assert!(trimmed.verify_checksum());
    }

    /// Test message injection works correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_session_writer_inject_message() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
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
        assert_eq!(lines.len(), 5, "Should have 5 entries after injection");

        // Verify last entry is the injected user message.
        let last_entry: ClaudeSessionEntry =
            serde_json::from_str(lines[4]).expect("Failed to parse last entry");
        assert_eq!(last_entry.entry_type, "user");
        assert_eq!(last_entry.message.role, "user");
        match &last_entry.message.content {
            ClaudeContent::Text(text) => {
                assert_eq!(text, "Please continue with the analysis.");
            }
            _ => panic!("Expected Text content for user message"),
        }

        // Verify parent UUID points to previous entry
        let prev_entry: ClaudeSessionEntry =
            serde_json::from_str(lines[3]).expect("Failed to parse previous entry");
        assert_eq!(
            last_entry.parent_uuid,
            Some(prev_entry.uuid.clone()),
            "Injected message should point to previous entry"
        );
    }

    /// Test generating partial session file.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_partial_session() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        // Generate session with only first event (agent message)
        let content = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session file");

        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(lines.len(), 1, "Should have 1 entry");

        let entry: ClaudeSessionEntry =
            serde_json::from_str(lines[0]).expect("Failed to parse entry");
        assert_eq!(entry.entry_type, "assistant");
    }

    /// Test generating empty session file.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_empty_session() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        // Generate session with no events
        let content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate empty session file");

        assert!(content.is_empty());
        assert!(content.verify_checksum());
    }

    /// Test error handling for out-of-bounds event index.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_session_out_of_bounds() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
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
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        assert_eq!(writer.file_extension(), "jsonl");
    }

    /// Test storage pattern with various paths.
    #[test]
    #[serial_test::parallel(env)]
    fn test_storage_pattern() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());

        // Test typical project path
        // Use forward-slash normalization for cross-platform comparison
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        assert!(
            pattern_str.ends_with(".claude/projects/-home-user-project"),
            "Expected pattern ending with .claude/projects/-home-user-project, got: {}",
            pattern_str,
        );

        // Test root path
        let pattern = writer.storage_pattern(Path::new("/"));
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        assert!(
            pattern_str.ends_with(".claude/projects/-"),
            "Expected pattern ending with .claude/projects/-, got: {}",
            pattern_str,
        );

        // Test path with multiple levels
        let pattern = writer.storage_pattern(Path::new("/home/user/code/my-project"));
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        assert!(
            pattern_str.ends_with(".claude/projects/-home-user-code-my-project"),
            "Expected pattern ending with .claude/projects/-home-user-code-my-project, got: {}",
            pattern_str,
        );
    }

    /// Test agent type.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        assert_eq!(writer.agent_type(), AgentType::ClaudeCode);
    }

    /// Test Clone implementation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_clone() {
        let writer1 = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let writer2 = writer1.clone();
        assert_eq!(writer1.agent_type(), writer2.agent_type());
        assert!(matches!(
            (&writer1.version, &writer2.version),
            (VersionStamp::Fixed(a), VersionStamp::Fixed(b)) if a == b && a == "2.0.15"
        ));
    }

    /// Test ClaudeSessionEntry serialization round-trip.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_entry_serialization() {
        let entries = vec![
            ClaudeSessionEntry::user_message(
                "Hello, Claude!".to_string(),
                "session-123".to_string(),
                "/workspace".to_string(),
                "2.0.15".to_string(),
                Some("main".to_string()),
                None,
            ),
            ClaudeSessionEntry::assistant_message(
                "Hello! How can I help you today?".to_string(),
                "session-123".to_string(),
                "/workspace".to_string(),
                "2.0.15".to_string(),
                Some("main".to_string()),
                Some("prev-uuid".to_string()),
                Some("claude-3-opus".to_string()),
            ),
            ClaudeSessionEntry::tool_use(
                "Read".to_string(),
                "toolu_abc123".to_string(),
                serde_json::json!({"file_path": "test.txt"}),
                "session-123".to_string(),
                "/workspace".to_string(),
                "2.0.15".to_string(),
                Some("main".to_string()),
                Some("prev-uuid-2".to_string()),
                Some("claude-3-opus".to_string()),
            ),
            ClaudeSessionEntry::tool_result(
                "toolu_abc123".to_string(),
                "File contents here".to_string(),
                false,
                "session-123".to_string(),
                "/workspace".to_string(),
                "2.0.15".to_string(),
                Some("main".to_string()),
                Some("prev-uuid-3".to_string()),
            ),
        ];

        for entry in &entries {
            let json = serde_json::to_string(entry).expect("Failed to serialize");
            let deserialized: ClaudeSessionEntry =
                serde_json::from_str(&json).expect("Failed to deserialize");

            // Compare key fields (UUIDs are generated, so we compare structure)
            assert_eq!(entry.entry_type, deserialized.entry_type);
            assert_eq!(entry.session_id, deserialized.session_id);
            assert_eq!(entry.cwd, deserialized.cwd);
            assert_eq!(entry.version, deserialized.version);
            assert_eq!(entry.message.role, deserialized.message.role);
        }
    }

    /// Test ClaudeContent variants serialization.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_content_serialization() {
        // Test Text variant
        let text_content = ClaudeContent::Text("Hello, world!".to_string());
        let json = serde_json::to_string(&text_content).expect("Failed to serialize");
        let deserialized: ClaudeContent =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(text_content, deserialized);

        // Test Blocks variant with various block types
        let blocks_content = ClaudeContent::Blocks(vec![
            ClaudeContentBlock::Text {
                text: "Some text".to_string(),
            },
            ClaudeContentBlock::ToolUse {
                id: "toolu_123".to_string(),
                name: "Read".to_string(),
                input: serde_json::json!({"path": "test.txt"}),
            },
        ]);
        let json = serde_json::to_string(&blocks_content).expect("Failed to serialize");
        let deserialized: ClaudeContent =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(blocks_content, deserialized);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_current_claude_bookkeeping_entry_deserializes() {
        let json = r#"{"type":"summary","summary":"short session title","leafUuid":"entry-1"}"#;
        let entry: ClaudeSessionEntry =
            serde_json::from_str(json).expect("summary rows should not be parse errors");

        assert_eq!(entry.entry_type, "summary");
        assert_eq!(entry.message, ClaudeMessage::default());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_current_claude_tool_result_array_content_deserializes() {
        let json = r#"{
            "type":"user",
            "message":{
                "role":"user",
                "content":[{
                    "type":"tool_result",
                    "tool_use_id":"toolu_1",
                    "content":[{"type":"text","text":"line one"},{"type":"text","text":"line two"}]
                }]
            },
            "uuid":"entry-1",
            "timestamp":"2026-05-14T12:00:00.000Z"
        }"#;
        let entry: ClaudeSessionEntry =
            serde_json::from_str(json).expect("tool result array content should parse");
        let ClaudeContent::Blocks(blocks) = entry.message.content else {
            panic!("expected content blocks");
        };
        let ClaudeContentBlock::ToolResult {
            content, is_error, ..
        } = &blocks[0]
        else {
            panic!("expected tool result block");
        };

        assert_eq!(content, "line one\nline two");
        assert!(!is_error);
    }

    /// Test thinking messages are skipped.
    #[test]
    #[serial_test::parallel(env)]
    fn test_thinking_messages_skipped() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

        // Add a thinking message (should be skipped)
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Let me think about this...".to_string(),
                is_thinking: true,
            },
            0,
        ));

        // Add a regular message (should be included)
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

        let entries = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Only one entry (the non-thinking message)
        assert_eq!(entries.len(), 1);
        match &entries[0].message.content {
            ClaudeContent::Blocks(blocks) => {
                if let ClaudeContentBlock::Text { text } = &blocks[0] {
                    assert_eq!(text, "Here is my response.");
                }
            }
            ClaudeContent::Text(_) => {
                panic!("Expected Blocks content for assistant message");
            }
        }
    }

    /// Test encode_project_path function.
    #[test]
    #[serial_test::parallel(env)]
    fn test_encode_project_path() {
        assert_eq!(
            encode_project_path(Path::new("/home/user/project")),
            "-home-user-project"
        );
        assert_eq!(encode_project_path(Path::new("/")), "-");
        assert_eq!(encode_project_path(Path::new("/tmp")), "-tmp");
        assert_eq!(
            encode_project_path(Path::new("/home/user/my-project/src")),
            "-home-user-my-project-src"
        );
    }

    /// A recorded Claude Code call id is kept once; a second use of it, a
    /// position id and an id outside the Messages API's alphabet get fresh
    /// ones.
    #[test]
    #[serial_test::parallel(env)]
    fn a_recorded_tool_id_is_kept_once_and_others_are_fresh() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(tool_id_for_event("toolu_0000", &mut used), "toolu_0000");
        for other in ["toolu_0000", "ahr-3", "call_abc", "toolu_", "toolu_a b"] {
            let id = tool_id_for_event(other, &mut used);
            assert_ne!(id, other, "{other}");
            assert!(id.starts_with("toolu_") && id.len() == 30, "{other}: {id}");
        }
        assert_eq!(used.len(), 6, "every id is distinct: {used:?}");
    }

    /// Test generate_tool_id format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_tool_id_format() {
        let tool_id = generate_tool_id();
        assert!(
            tool_id.starts_with("toolu_"),
            "Tool ID should start with 'toolu_'"
        );
        assert!(
            tool_id.len() > 6,
            "Tool ID should have content after prefix"
        );

        // Generate multiple to ensure uniqueness
        let tool_id2 = generate_tool_id();
        assert_ne!(tool_id, tool_id2, "Generated tool IDs should be unique");
    }

    /// Test error tool result format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_error_tool_result() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());

        let metadata =
            SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

        // Add a tool execution with error result
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({"file_path": "/nonexistent/file.txt"}),
                result: AhToolResult::error("File not found: /nonexistent/file.txt"),
                duration_ms: 5,
            },
            0,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let entries = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Should have tool_use and tool_result entries
        assert_eq!(entries.len(), 2);

        // Check tool_result entry
        let tool_result_entry = &entries[1];
        match &tool_result_entry.message.content {
            ClaudeContent::Blocks(blocks) => {
                if let ClaudeContentBlock::ToolResult {
                    is_error, content, ..
                } = &blocks[0]
                {
                    assert!(*is_error, "Should be marked as error");
                    assert!(
                        content.contains("File not found"),
                        "Should contain error message"
                    );
                }
            }
            _ => panic!("Expected Blocks content"),
        }
    }

    /// Test injecting message into empty session.
    #[test]
    #[serial_test::parallel(env)]
    fn test_inject_into_empty_session() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        let mut content = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("Failed to generate empty session");

        assert!(content.is_empty());

        writer
            .inject_message(&mut content, "First message")
            .expect("Should inject into empty session");

        let content_str = content.as_str().expect("Should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        assert_eq!(lines.len(), 1);

        let entry: ClaudeSessionEntry = serde_json::from_str(lines[0]).expect("Should parse");
        assert_eq!(entry.entry_type, "user");
        assert!(
            entry.parent_uuid.is_none(),
            "First entry should have no parent"
        );
    }

    /// Test trimming with fewer entries than requested.
    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_with_fewer_entries() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        // Create a file with only 2 entries
        let partial = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session");

        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let temp_file = temp_dir.path().join("session.jsonl");
        std::fs::write(&temp_file, &partial.bytes).expect("Failed to write temp file");

        // Request trimming to 10 events (more than available)
        let trimmed = writer
            .trim_session_file(&temp_file, 10, &timeline)
            .expect("Should handle fewer entries gracefully");

        let trimmed_str = trimmed.as_str().expect("Should be valid UTF-8");
        let lines: Vec<&str> = trimmed_str.lines().collect();
        // Should get the single available entry.
        assert_eq!(lines.len(), 1);
    }

    /// Test trimming file that doesn't exist.
    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_nonexistent_file() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        let result =
            writer.trim_session_file(Path::new("/nonexistent/path/session.jsonl"), 5, &timeline);

        assert!(result.is_err());
    }

    /// Test session entry fields are populated correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_entry_fields() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let entries = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Check common fields
        for entry in &entries {
            assert_eq!(entry.session_id, "test-session-001");
            assert_eq!(entry.cwd, "/home/user/project");
            assert_eq!(entry.version, "2.0.15");
            assert_eq!(entry.git_branch, Some("main".to_string()));
            assert!(!entry.is_sidechain);
            assert_eq!(entry.user_type, "external");

            // Verify timestamp format (ISO 8601 with milliseconds)
            assert!(entry.timestamp.contains("T"));
            assert!(entry.timestamp.ends_with("Z"));
        }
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

    /// Test that find_dangling_tool_use_ids detects unmatched tool_use blocks.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_dangling_tool_use_ids() {
        // Create entries with a tool_use but no matching tool_result
        let tool_use_entry = ClaudeSessionEntry::tool_use(
            "Read".to_string(),
            "toolu_dangling123".to_string(),
            serde_json::json!({"file_path": "test.txt"}),
            "session-1".to_string(),
            "/workspace".to_string(),
            "2.0.15".to_string(),
            None,
            None,
            None,
        );

        let entries = vec![tool_use_entry];
        let dangling = ClaudeCodeSessionWriter::find_dangling_tool_use_ids(&entries);
        assert_eq!(dangling.len(), 1);
        assert_eq!(dangling[0], "toolu_dangling123");
    }

    /// Test that matched tool_use/tool_result pairs are not reported as dangling.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_dangling_tool_use_ids_matched() {
        let tool_use_entry = ClaudeSessionEntry::tool_use(
            "Read".to_string(),
            "toolu_matched456".to_string(),
            serde_json::json!({"file_path": "test.txt"}),
            "session-1".to_string(),
            "/workspace".to_string(),
            "2.0.15".to_string(),
            None,
            None,
            None,
        );
        let tool_result_entry = ClaudeSessionEntry::tool_result(
            "toolu_matched456".to_string(),
            "file contents".to_string(),
            false,
            "session-1".to_string(),
            "/workspace".to_string(),
            "2.0.15".to_string(),
            None,
            Some(tool_use_entry.uuid.clone()),
        );

        let entries = vec![tool_use_entry, tool_result_entry];
        let dangling = ClaudeCodeSessionWriter::find_dangling_tool_use_ids(&entries);
        assert!(dangling.is_empty());
    }

    /// Test that dangling tool_use gets a synthetic error result in session output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dangling_tool_use_synthesizes_error_result() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());

        // Manually construct entries with a dangling tool_use, then use
        // events_to_entries indirectly by constructing a scenario where
        // we inject a dangling entry and verify the output.
        //
        // Since events_to_entries always pairs tool_use/tool_result from
        // ToolExecution events, we test find_dangling_tool_use_ids on
        // manually constructed entries and verify the synthesis logic.
        let tool_id = "toolu_interrupted789".to_string();
        let mut entries = vec![
            ClaudeSessionEntry::assistant_message(
                "I will read the file.".to_string(),
                "session-1".to_string(),
                "/workspace".to_string(),
                "2.0.15".to_string(),
                None,
                None,
                None,
            ),
            ClaudeSessionEntry::tool_use(
                "Read".to_string(),
                tool_id.clone(),
                serde_json::json!({"file_path": "test.txt"}),
                "session-1".to_string(),
                "/workspace".to_string(),
                "2.0.15".to_string(),
                None,
                None,
                None,
            ),
        ];

        // Verify it's dangling before synthesis
        let dangling = ClaudeCodeSessionWriter::find_dangling_tool_use_ids(&entries);
        assert_eq!(dangling.len(), 1);
        assert_eq!(dangling[0], tool_id);

        // Simulate the synthesis logic from events_to_entries
        let last_uuid = entries.last().map(|e| e.uuid.clone());
        for dangling_id in dangling {
            let entry = ClaudeSessionEntry::tool_result(
                dangling_id,
                "Tool execution was interrupted".to_string(),
                true,
                "session-1".to_string(),
                "/workspace".to_string(),
                "2.0.15".to_string(),
                None,
                last_uuid.clone(),
            );
            entries.push(entry);
        }

        // Verify the synthetic result
        assert_eq!(entries.len(), 3);
        let synthetic = &entries[2];
        assert_eq!(synthetic.entry_type, "user");
        match &synthetic.message.content {
            ClaudeContent::Blocks(blocks) => {
                assert_eq!(blocks.len(), 1);
                match &blocks[0] {
                    ClaudeContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        assert_eq!(tool_use_id, &tool_id);
                        assert_eq!(content, "Tool execution was interrupted");
                        assert!(*is_error, "Synthetic result should have is_error: true");
                    }
                    _ => panic!("Expected ToolResult block"),
                }
            }
            _ => panic!("Expected Blocks content"),
        }

        // Verify no more dangling after synthesis
        let dangling_after = ClaudeCodeSessionWriter::find_dangling_tool_use_ids(&entries);
        assert!(dangling_after.is_empty());

        // Verify the result can be serialized to valid JSONL
        let jsonl = writer.entries_to_jsonl(entries.iter()).expect("Should serialize");
        assert!(!jsonl.is_empty());
    }

    // -- Version stamping without a placeholder (Native-Session-Migration R5) --

    /// Every entry's `version` in generated JSONL.
    fn stamped_versions(bytes: &[u8]) -> Vec<String> {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).expect("JSONL line");
                value["version"].as_str().expect("every entry carries a version").to_string()
            })
            .collect()
    }

    /// A fork writer whose installed-version lookup answers `answer` and
    /// counts how often it was asked.
    fn fork_writer(
        answer: Result<&'static str, &'static str>,
    ) -> (ClaudeCodeSessionWriter, Arc<std::sync::atomic::AtomicUsize>) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        let writer = ClaudeCodeSessionWriter::for_forks_with_installed_version(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            answer.map(str::to_string).map_err(str::to_string)
        });
        (writer, calls)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_is_stamped_with_the_version_its_source_session_recorded() {
        let (writer, calls) = fork_writer(Ok("9.9.9"));
        let mut timeline = create_test_timeline();
        timeline.session = timeline.session.clone().with_agent_version("2.1.42");
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let versions = stamped_versions(&content.bytes);
        assert!(!versions.is_empty());
        assert!(versions.iter().all(|v| v == "2.1.42"), "{versions:?}");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the installed claude is not asked when the source records a version"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_without_a_recorded_version_gets_the_installed_one_asked_once() {
        let (writer, calls) = fork_writer(Ok("2.1.300"));
        let timeline = create_test_timeline();
        assert_eq!(timeline.session.agent_version, None);
        for _ in 0..2 {
            let content = writer
                .generate_session_file(&timeline, timeline.len(), &timeline.session)
                .expect("generate");
            let versions = stamped_versions(&content.bytes);
            assert!(!versions.is_empty());
            assert!(versions.iter().all(|v| v == "2.1.300"), "{versions:?}");
        }
        // A blank recorded version counts as none.
        let mut blank = timeline.clone();
        blank.session.agent_version = Some("  ".to_string());
        let content = writer
            .generate_session_file(&blank, blank.len(), &blank.session)
            .expect("generate");
        assert!(stamped_versions(&content.bytes).iter().all(|v| v == "2.1.300"));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the installed version is cached by the writer"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_with_no_version_anywhere_is_refused_and_never_stamps_a_placeholder() {
        let (writer, calls) = fork_writer(Err("`claude` was not found on PATH"));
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
        // Injecting into an empty session needs a version too.
        let mut empty = SessionFileContent::with_auto_checksum(Vec::new(), JSONL_MIME_TYPE);
        assert!(writer.inject_message(&mut empty, "hello").is_err());
        assert!(empty.bytes.is_empty(), "nothing was written");
        // A failure is not cached: each attempt asks again.
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_injected_turn_keeps_the_forked_version() {
        let (writer, calls) = fork_writer(Ok("2.1.300"));
        let mut timeline = create_test_timeline();
        timeline.session.agent_version = Some("2.1.42".to_string());
        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        writer.inject_message(&mut content, "continue").expect("inject");
        let versions = stamped_versions(&content.bytes);
        assert!(versions.iter().all(|v| v == "2.1.42"), "{versions:?}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Into an empty session (a fork at event 0) the installed version
        // goes, as there is no forked entry to read one from.
        let mut empty = SessionFileContent::with_auto_checksum(Vec::new(), JSONL_MIME_TYPE);
        writer.inject_message(&mut empty, "first").expect("inject into empty");
        assert_eq!(stamped_versions(&empty.bytes), vec!["2.1.300".to_string()]);
    }

    // -- `message.model` on every assistant record (Native-Session-Migration R5) --

    /// `(type, message.model)` of every entry in generated JSONL.
    fn stamped_models(bytes: &[u8]) -> Vec<(String, Option<String>)> {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).expect("JSONL line");
                (
                    value["type"].as_str().expect("every entry has a type").to_string(),
                    value["message"]["model"].as_str().map(str::to_string),
                )
            })
            .collect()
    }

    /// Generated JSONL for the test timeline with `model` as the source's.
    fn generated_with_model(model: Option<&str>) -> Vec<u8> {
        let writer = ClaudeCodeSessionWriter::new("2.1.195".to_string());
        let mut timeline = create_test_timeline();
        timeline.session.model = model.map(str::to_string);
        writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate")
            .bytes
    }

    #[test]
    #[serial_test::parallel(env)]
    fn assistant_records_keep_the_model_the_source_names() {
        let models = stamped_models(&generated_with_model(Some("gemini-3-pro")));
        let assistant: Vec<_> = models.iter().filter(|(kind, _)| kind == "assistant").collect();
        assert!(
            assistant.len() >= 2,
            "vacuity guard: a text and a tool_use assistant record: {models:?}"
        );
        assert!(
            assistant.iter().all(|(_, model)| model.as_deref() == Some("gemini-3-pro")),
            "{models:?}"
        );
    }

    /// Claude Code 2.1.195 hangs resuming a session with an assistant record
    /// that lacks `message.model`, so a source without a model (AntiGravity)
    /// gets Claude Code's own model-less marker, never a missing field and
    /// never an invented model name.
    #[test]
    #[serial_test::parallel(env)]
    fn assistant_records_without_a_source_model_get_the_synthetic_marker() {
        assert_eq!(SYNTHETIC_MODEL, "<synthetic>");
        for source in [None, Some(""), Some("   ")] {
            let bytes = generated_with_model(source);
            let models = stamped_models(&bytes);
            let assistant: Vec<_> = models.iter().filter(|(kind, _)| kind == "assistant").collect();
            assert!(assistant.len() >= 2, "vacuity guard: {models:?}");
            assert!(
                assistant.iter().all(|(_, model)| model.as_deref() == Some(SYNTHETIC_MODEL)),
                "{source:?}: {models:?}"
            );
            // User records (prompts and tool results) carry no model, as in
            // Claude Code's own files.
            assert!(
                models
                    .iter()
                    .filter(|(kind, _)| kind == "user")
                    .all(|(_, model)| model.is_none()),
                "{source:?}: {models:?}"
            );
            assert!(
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .filter(|line| line.contains("\"type\":\"assistant\""))
                    .all(|line| line.contains("\"model\":\"<synthetic>\"")),
                "the field is serialized, not just defaulted on read"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_assistant_constructors_always_set_a_model() {
        let text = ClaudeSessionEntry::assistant_message(
            "hi".to_string(),
            "s".to_string(),
            "/w".to_string(),
            "2.1.195".to_string(),
            None,
            None,
            None,
        );
        assert_eq!(text.message.model.as_deref(), Some(SYNTHETIC_MODEL));
        let tool = ClaudeSessionEntry::tool_use(
            "Read".to_string(),
            "toolu_1".to_string(),
            serde_json::json!({}),
            "s".to_string(),
            "/w".to_string(),
            "2.1.195".to_string(),
            None,
            None,
            Some("claude-opus-4-6".to_string()),
        );
        assert_eq!(tool.message.model.as_deref(), Some("claude-opus-4-6"));
    }

    /// A turn injected for a session names that session and its directory
    /// (`inject_message_for`): in an empty session, which has no entry to
    /// take them from (a fork at the first event), and after entries that
    /// name another session, which it still threads after and takes the
    /// version and branch of.
    #[test]
    #[serial_test::parallel(env)]
    fn an_injected_turn_names_the_session_it_is_injected_for() {
        let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
        let timeline = create_test_timeline();
        let fork_id = "5d1c7a3e-2b4f-4c6d-8e9f-0a1b2c3d4e5f";
        let session = SessionFileIdentity::new(fork_id, Path::new("/srv/fork-workspace"));

        let mut empty = writer
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("an empty session");
        writer.inject_message_for(&mut empty, "First message", session).expect("inject");
        let entries = writer.parse_jsonl(&empty.bytes).expect("parse");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].session_id, fork_id);
        assert_eq!(entries[0].cwd, "/srv/fork-workspace");
        assert_eq!(entries[0].version, "2.0.15");
        assert!(entries[0].parent_uuid.is_none());
        assert!(empty.verify_checksum());

        let mut forked = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("a forked prefix");
        let last = writer.parse_jsonl(&forked.bytes).expect("parse").pop().expect("an entry");
        assert_ne!(last.session_id, fork_id, "the prefix names another session");
        writer.inject_message_for(&mut forked, "Next message", session).expect("inject");
        let turn = writer.parse_jsonl(&forked.bytes).expect("parse").pop().expect("the turn");
        assert_eq!(turn.session_id, fork_id);
        assert_eq!(turn.cwd, "/srv/fork-workspace");
        assert_eq!(turn.parent_uuid.as_deref(), Some(last.uuid.as_str()));
        assert_eq!(turn.version, last.version);
        assert_eq!(turn.git_branch, last.git_branch);
        assert!(forked.verify_checksum());
    }
}
