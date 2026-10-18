// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex session writer implementation.
//!
//! This module provides [`CodexSessionWriter`] that generates session files
//! in the JSONL "rollout" format used by Codex CLI. The format features a
//! session_meta header on the first line followed by rollout items (messages,
//! shell calls, function calls, etc.).
//!
//! # Rollout File Structure
//!
//! Codex session files are stored at:
//! ```text
//! ~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
//! ```
//!
//! # Entry Types
//!
//! - **session_meta**: First line with session metadata and git state
//! - **message**: User or assistant messages with role and content blocks
//! - **local_shell_call**: Shell command executions (Bash tool results)
//! - **function_call**: Generic tool/function calls
//! - **event_msg**: Informational events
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
    /// User or assistant message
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
/// Contains session metadata and optional git state information.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexSessionMetaPayload {
    /// Core session metadata
    pub meta: CodexMeta,
    /// Optional git repository state
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<CodexGitState>,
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
    /// Optional custom instructions provided to the session
    #[serde(skip_serializing_if = "Option::is_none")]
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

/// Payload for message entries.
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
/// Informational events that occur during the session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CodexEventMsgPayload {
    /// Event message content
    pub message: String,
    /// Optional event level (info, warn, error)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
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
                    ah_core::Error::generic(format!(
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

    /// Create the session_meta header line.
    ///
    /// # Arguments
    ///
    /// * `session_metadata` - Session metadata to include in the header
    ///
    /// # Returns
    ///
    /// A [`CodexRolloutLine`] containing the session_meta header.
    fn create_session_meta_header(
        &self,
        session_metadata: &SessionMetadata,
        cli_version: &str,
    ) -> CodexRolloutLine {
        let meta = CodexMeta {
            id: session_metadata.session_id.clone(),
            timestamp: format_timestamp(session_metadata.started_at),
            cwd: session_metadata.cwd.to_string_lossy().to_string(),
            originator: DEFAULT_ORIGINATOR.to_string(),
            cli_version: cli_version.to_string(),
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

    /// Convert observed events to Codex rollout lines.
    ///
    /// This method handles the conversion of observed events to Codex rollout
    /// format, mapping different event types to their corresponding rollout items:
    /// - `UserMessage` -> Message with role "user"
    /// - `AgentMessage` -> Message with role "assistant"
    /// - `ToolExecution` (Bash) -> LocalShellCall
    /// - `ToolExecution` (other) -> FunctionCall
    /// - `TerminalCommand` -> LocalShellCall
    ///
    /// # Arguments
    ///
    /// * `timeline` - The event timeline to convert
    /// * `up_to_event_index` - Convert events up to (but not including) this index
    /// * `session_metadata` - Session metadata for the header
    ///
    /// # Returns
    ///
    /// A vector of Codex rollout lines including the session_meta header.
    fn events_to_lines(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
        cli_version: &str,
    ) -> Vec<CodexRolloutLine> {
        let mut lines: Vec<CodexRolloutLine> = Vec::new();

        // Always start with the session_meta header
        lines.push(self.create_session_meta_header(session_metadata, cli_version));

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    // Map agent messages to Message items
                    let content_block = if *is_thinking {
                        CodexContentBlock::Thinking {
                            thinking: content.clone(),
                        }
                    } else {
                        CodexContentBlock::Text {
                            text: content.clone(),
                        }
                    };

                    let line = CodexRolloutLine::with_timestamp(
                        event.started_at,
                        CodexRolloutItem::Message {
                            payload: CodexMessagePayload {
                                role: "assistant".to_string(),
                                content: vec![content_block],
                            },
                        },
                    );
                    lines.push(line);
                }

                ObservedEventKind::UserMessage { content } => {
                    let line = CodexRolloutLine::with_timestamp(
                        event.started_at,
                        CodexRolloutItem::Message {
                            payload: CodexMessagePayload {
                                role: "user".to_string(),
                                content: vec![CodexContentBlock::Text {
                                    text: content.clone(),
                                }],
                            },
                        },
                    );
                    lines.push(line);
                }

                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let call_id = generate_call_id();

                    // Determine status based on result
                    let status = if result.is_error {
                        "failed"
                    } else {
                        "completed"
                    }
                    .to_string();

                    if tool_name == "Bash" || tool_name == "bash" {
                        // Map Bash tool to LocalShellCall
                        let command =
                            args.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let cwd = args.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());

                        let line = CodexRolloutLine::with_timestamp(
                            event.started_at,
                            CodexRolloutItem::LocalShellCall {
                                payload: CodexLocalShellCallPayload {
                                    call_id,
                                    status,
                                    action: CodexShellAction { command, cwd },
                                    output: Some(result.content.clone()),
                                },
                            },
                        );
                        lines.push(line);
                    } else {
                        // Map other tools to FunctionCall
                        let arguments =
                            serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());

                        let line = CodexRolloutLine::with_timestamp(
                            event.started_at,
                            CodexRolloutItem::FunctionCall {
                                payload: CodexFunctionCallPayload {
                                    name: tool_name.clone(),
                                    arguments,
                                    call_id: call_id.clone(),
                                },
                            },
                        );
                        lines.push(line);

                        let output_line = CodexRolloutLine::with_timestamp(
                            event.started_at,
                            CodexRolloutItem::FunctionCallOutput {
                                payload: CodexFunctionCallOutputPayload {
                                    call_id,
                                    output: result.content.clone(),
                                },
                            },
                        );
                        lines.push(output_line);
                    }
                }

                ObservedEventKind::TerminalCommand {
                    command,
                    args,
                    exit_code,
                    ..
                } => {
                    // Map terminal commands to LocalShellCall
                    let full_command = if args.is_empty() {
                        command.clone()
                    } else {
                        format!("{} {}", command, args.join(" "))
                    };

                    let status = match exit_code {
                        Some(0) => "completed",
                        Some(_) => "failed",
                        None => "failed", // Killed by signal
                    }
                    .to_string();

                    let line = CodexRolloutLine::with_timestamp(
                        event.started_at,
                        CodexRolloutItem::LocalShellCall {
                            payload: CodexLocalShellCallPayload {
                                call_id: generate_call_id(),
                                status,
                                action: CodexShellAction {
                                    command: full_command,
                                    cwd: None,
                                },
                                output: None,
                            },
                        },
                    );
                    lines.push(line);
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
                CodexRolloutItem::FunctionCallOutput { payload } => {
                    output_ids.insert(payload.call_id.clone());
                }
                _ => {}
            }
        }

        call_ids.into_iter().filter(|id| !output_ids.contains(id)).collect()
    }
}

impl AgentSessionWriter for CodexSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Codex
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

        let cli_version = self.version.resolve(session_metadata)?;

        // Convert observed events to rollout lines
        let lines =
            self.events_to_lines(timeline, up_to_event_index, session_metadata, &cli_version);

        // Serialize to JSONL
        let bytes = self.lines_to_jsonl(lines.iter()).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize session lines: {}", e))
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
        let lines = self.parse_jsonl(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        // Always keep the session_meta header (first line)
        // Then trim the remaining lines based on the event index
        // The +1 accounts for the session_meta header line
        let line_count = std::cmp::min(up_to_event_index + 1, lines.len());

        // Also validate against the timeline if it has fewer events
        let actual_count = std::cmp::min(line_count, timeline.len() + 1);

        // Trim to the specified event boundary
        let trimmed_lines: Vec<&CodexRolloutLine> = lines.iter().take(actual_count).collect();

        // Serialize back to JSONL
        let bytes = self.lines_to_jsonl(trimmed_lines.into_iter()).map_err(|e| {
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
        // Create a user message line
        let line = CodexRolloutLine::new(CodexRolloutItem::Message {
            payload: CodexMessagePayload {
                role: "user".to_string(),
                content: vec![CodexContentBlock::Text {
                    text: message.to_string(),
                }],
            },
        });

        // Serialize the line
        let line_json = serde_json::to_string(&line).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize user message: {}", e))
        })?;

        // Append to the content (with newline)
        session_content.bytes.extend_from_slice(line_json.as_bytes());
        session_content.bytes.push(b'\n');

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
                // Verify meta fields
                assert_eq!(payload.meta.id, "test-session-001");
                assert_eq!(payload.meta.cwd, "/home/user/project");
                assert_eq!(payload.meta.originator, "codex-cli");
                assert_eq!(payload.meta.cli_version, "0.130.0");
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

    /// Test that rollout items match Codex RolloutItem variants.
    ///
    /// Verification requirement: test_codex_rollout_item_types
    #[test]
    fn test_codex_rollout_item_types() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Verify we have the expected number of lines:
        // 1 session_meta + 4 timeline events + 1 FunctionCallOutput paired
        // with the non-Bash ToolExecution.
        assert_eq!(lines.len(), 6, "Should have 6 lines");

        // Verify types in order:
        // 0: session_meta
        assert!(
            matches!(&lines[0].item, CodexRolloutItem::SessionMeta { .. }),
            "Line 0 should be SessionMeta"
        );

        // 1: message (agent message)
        assert!(
            matches!(&lines[1].item, CodexRolloutItem::Message { .. }),
            "Line 1 should be Message"
        );

        // 2: local_shell_call (Bash tool)
        assert!(
            matches!(&lines[2].item, CodexRolloutItem::LocalShellCall { .. }),
            "Line 2 should be LocalShellCall"
        );

        // 3: function_call (Read tool)
        assert!(
            matches!(&lines[3].item, CodexRolloutItem::FunctionCall { .. }),
            "Line 3 should be FunctionCall"
        );

        // 4: function_call_output (Read tool result)
        assert!(
            matches!(&lines[4].item, CodexRolloutItem::FunctionCallOutput { .. }),
            "Line 4 should be FunctionCallOutput"
        );

        // 5: message (agent message)
        assert!(
            matches!(&lines[5].item, CodexRolloutItem::Message { .. }),
            "Line 5 should be Message"
        );
    }

    /// Test LocalShellCall serialization format.
    ///
    /// Verification requirement: test_codex_local_shell_call_format
    #[test]
    fn test_codex_local_shell_call_format() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Find the LocalShellCall line (index 2)
        let shell_call_line = &lines[2];

        match &shell_call_line.item {
            CodexRolloutItem::LocalShellCall { payload } => {
                // Verify call_id format
                assert!(
                    payload.call_id.starts_with("call_"),
                    "call_id should start with 'call_'"
                );
                assert!(
                    payload.call_id.len() > 5,
                    "call_id should have content after prefix"
                );

                // Verify status
                assert_eq!(payload.status, "completed", "Status should be 'completed'");

                // Verify action
                assert_eq!(payload.action.command, "ls -la", "Command should match");
                assert_eq!(
                    payload.action.cwd,
                    Some("/home/user/project".to_string()),
                    "cwd should match"
                );

                // Verify output
                assert!(payload.output.is_some(), "Output should be present");
                assert!(
                    payload.output.as_ref().unwrap().contains("file1.txt"),
                    "Output should contain file listing"
                );
            }
            _ => panic!(
                "Expected LocalShellCall item, got {:?}",
                shell_call_line.item
            ),
        }

        // Verify JSON serialization roundtrip
        let json = serde_json::to_string(shell_call_line).expect("Failed to serialize");
        let deserialized: CodexRolloutLine =
            serde_json::from_str(&json).expect("Failed to deserialize");
        assert_eq!(
            shell_call_line, &deserialized,
            "Serialization roundtrip should preserve data"
        );
    }

    /// Test FunctionCall serialization format.
    ///
    /// Verification requirement: test_codex_function_call_format
    #[test]
    fn test_codex_function_call_format() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("Failed to generate session file");

        let lines = writer.parse_jsonl(&content.bytes).expect("Failed to parse session file");

        // Find the FunctionCall line (index 3)
        let function_call_line = &lines[3];

        match &function_call_line.item {
            CodexRolloutItem::FunctionCall { payload } => {
                // Verify name
                assert_eq!(payload.name, "Read", "Function name should be 'Read'");

                // Verify call_id format
                assert!(
                    payload.call_id.starts_with("call_"),
                    "call_id should start with 'call_'"
                );

                // Verify arguments is a valid JSON string
                let args: serde_json::Value = serde_json::from_str(&payload.arguments)
                    .expect("Arguments should be valid JSON");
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

        assert_eq!(lines.len(), 2, "session_meta plus one user message");
        match &lines[1].item {
            CodexRolloutItem::Message { payload } => {
                assert_eq!(payload.role, "user");
                assert_eq!(
                    payload.content,
                    vec![CodexContentBlock::Text {
                        text: "Please inspect the failing tests.".to_string()
                    }]
                );
            }
            other => panic!("expected user message line, got {other:?}"),
        }
    }

    /// Test trimming to event index works correctly.
    #[test]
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
    }

    /// Test message injection works correctly.
    #[test]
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
            7,
            "Should have 7 lines after injection (6 generated lines + 1 injected message)"
        );

        // Verify last line is the injected user message
        let last_line: CodexRolloutLine =
            serde_json::from_str(lines.last().expect("missing injected line"))
                .expect("Failed to parse last line");
        match &last_line.item {
            CodexRolloutItem::Message { payload } => {
                assert_eq!(payload.role, "user", "Role should be 'user'");
                assert_eq!(payload.content.len(), 1, "Should have one content block");
                match &payload.content[0] {
                    CodexContentBlock::Text { text } => {
                        assert_eq!(text, "Please continue with the analysis.");
                    }
                    _ => panic!("Expected Text content block"),
                }
            }
            _ => panic!("Expected Message item, got {:?}", last_line.item),
        }
    }

    /// Test generating partial session file.
    #[test]
    fn test_generate_partial_session() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        let timeline = create_test_timeline();

        // Generate session with only first event
        let content = writer
            .generate_session_file(&timeline, 1, &timeline.session)
            .expect("Failed to generate partial session file");

        let content_str = content.as_str().expect("Content should be valid UTF-8");
        let lines: Vec<&str> = content_str.lines().collect();
        // 1 session_meta header + 1 event = 2 lines
        assert_eq!(lines.len(), 2, "Should have 2 lines");
    }

    /// Test generating empty session file (just header).
    #[test]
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
    fn test_file_extension() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        assert_eq!(writer.file_extension(), "rollout.jsonl");
    }

    /// Test storage pattern.
    #[test]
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
    fn test_agent_type() {
        let writer = CodexSessionWriter::new("0.130.0".to_string());
        assert_eq!(writer.agent_type(), AgentType::Codex);
    }

    /// Test Clone implementation.
    #[test]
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
    fn a_fork_with_no_cli_version_anywhere_is_refused_and_never_stamps_a_placeholder() {
        let (writer, calls) = fork_writer(Err("`codex` was not found on PATH"));
        let timeline = create_test_timeline();
        let err = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect_err("no version to stamp");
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
    fn a_fork_writer_probing_a_stand_in_codex_stamps_its_version() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("temp dir");
        let codex = temp.path().join("codex");
        std::fs::write(&codex, "#!/bin/sh\necho 'codex-cli 0.177.0'\n").expect("write codex");
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).expect("chmod");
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

        // Should have header + 2 messages = 3 lines
        assert_eq!(lines.len(), 3);

        // Verify thinking message
        match &lines[1].item {
            CodexRolloutItem::Message { payload } => {
                assert_eq!(payload.content.len(), 1);
                match &payload.content[0] {
                    CodexContentBlock::Thinking { thinking } => {
                        assert_eq!(thinking, "Let me think about this...");
                    }
                    _ => panic!("Expected Thinking content block"),
                }
            }
            _ => panic!("Expected Message item"),
        }

        // Verify regular message
        match &lines[2].item {
            CodexRolloutItem::Message { payload } => {
                assert_eq!(payload.content.len(), 1);
                match &payload.content[0] {
                    CodexContentBlock::Text { text } => {
                        assert_eq!(text, "Here is my response.");
                    }
                    _ => panic!("Expected Text content block"),
                }
            }
            _ => panic!("Expected Message item"),
        }
    }

    /// Test error tool result format.
    #[test]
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

        // Should have header + 1 shell call = 2 lines
        assert_eq!(lines.len(), 2);

        // Check LocalShellCall entry
        match &lines[1].item {
            CodexRolloutItem::LocalShellCall { payload } => {
                assert_eq!(payload.status, "failed", "Status should be 'failed'");
                assert!(
                    payload.output.as_ref().unwrap().contains("No such file"),
                    "Output should contain error message"
                );
            }
            _ => panic!("Expected LocalShellCall item"),
        }
    }

    /// Test injecting message into session with only header.
    #[test]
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
        assert_eq!(lines.len(), 2);

        let last_line: CodexRolloutLine = serde_json::from_str(lines[1]).expect("Should parse");
        match &last_line.item {
            CodexRolloutItem::Message { payload } => {
                assert_eq!(payload.role, "user");
            }
            _ => panic!("Expected Message item"),
        }
    }

    /// Test trimming with fewer entries than requested.
    #[test]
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
        // Should get header + 1 event = 2 lines
        assert_eq!(lines.len(), 2);
    }

    /// Test trimming file that doesn't exist.
    #[test]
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

    /// Test TerminalCommand mapping to LocalShellCall.
    #[test]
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

        // Should have header + 1 shell call = 2 lines
        assert_eq!(lines.len(), 2);

        match &lines[1].item {
            CodexRolloutItem::LocalShellCall { payload } => {
                assert_eq!(
                    payload.action.command, "cargo test --release",
                    "Command should include args"
                );
                assert_eq!(payload.status, "completed", "Status should be 'completed'");
            }
            _ => panic!("Expected LocalShellCall item"),
        }
    }

    /// Test CodexRolloutLine serialization roundtrip.
    #[test]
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
                    message: "Session started".to_string(),
                    level: Some("info".to_string()),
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
            matches!(&lines[1].item, CodexRolloutItem::FunctionCall { .. }),
            "completed non-Bash tools should serialize as FunctionCall"
        );
        match &lines[2].item {
            CodexRolloutItem::FunctionCallOutput { payload } => {
                assert_eq!(payload.output, "file contents");
            }
            other => panic!("Expected FunctionCallOutput item, got {:?}", other),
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
