// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal ACP client runner that bridges ACP stdio to the Agent Activity TUI.
//!
//! Flow:
//! 1. Spawn the ACP server/binary with stdio pipes.
//! 2. Use the vendored acp-rust-sdk to speak ACP over stdio and collect
//!    `SessionUpdate` notifications.
//! 3. Translate updates into Agent Activity rows with timestamps.
//! 4. Replay the collected activity via `agent_session_loop` (non-live for now).
//!
//! This is an initial scaffold; live streaming into the TUI and richer mappings
//! (terminal/tool/file events) will follow in the next milestone.
//!
//! # Architecture Note
//!
//! The TUI uses the SDK connection layer (ClientSideConnection) because:
//! 1. It's single-session (no multi-client multiplexing needed)
//! 2. It can use LocalSet + spawn_local pattern for optimal performance
//! 3. The SDK ensures protocol correctness and handles ACP framing
//! 4. Unlike the access point, the TUI doesn't need ID rewriting or session sharing
//!
//! See specs/Public/ACP-Gaps.status.org M5 for the rationale behind keeping
//! this architecture while using shared translation utilities from ah-acp-bridge.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use crate::view_model::task_execution::AgentActivityRow;
use crate::{
    agent_session_loop::{AgentActivityParams, run_agent_activity_on_thread},
    settings::Settings,
    terminal::TerminalConfig,
    theme::Theme,
    view_model::session_viewer_model::GutterConfig,
    viewer::ViewerConfig,
};
use agent_client_protocol::{self as acp, Agent};
use ah_core::task_manager::{
    SaveDraftResult, TaskEvent, TaskLaunchParams, TaskLaunchResult, TaskManager,
};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_domain_types::task::{TaskInfo, ToolStatus};
use ah_domain_types::{AcpLaunchCommand, LogLevel, TaskExecution, TaskState};
use ah_rest_api_contract::types::{
    SessionEvent, SessionLogLevel, SessionStatus, SessionToolStatus,
};
use anyhow::Context;
use chrono::Utc;
use libc;
use serde_json::json;
use similar::{ChangeTag, TextDiff};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::task::LocalSet;
use tokio::time::{Duration, timeout};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use uuid::Uuid;

// ============================================================================
// Raw ACP JSON-RPC Traffic Logger
// ============================================================================
//
// When the `acp-raw-log` feature is enabled and `AH_ACP_RAW_LOG` environment
// variable is set to a file path, all ACP JSON-RPC messages are logged to that
// file as newline-delimited JSON (NDJSON).
//
// Each line is a JSON object with:
// - "ts": ISO 8601 timestamp
// - "dir": "recv" (from agent) or "send" (to agent)
// - "msg": the raw JSON-RPC message
//
// Example usage:
//   AH_ACP_RAW_LOG=/tmp/acp-traffic.ndjson cargo run --features acp-raw-log ...

#[cfg(feature = "acp-raw-log")]
mod raw_log {
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use once_cell::sync::Lazy;

    /// Global raw log file handle, initialized on first use.
    static RAW_LOG_FILE: Lazy<Option<Mutex<File>>> = Lazy::new(|| {
        std::env::var("AH_ACP_RAW_LOG").ok().and_then(|path| {
            let path = PathBuf::from(path);
            // Create parent directories if needed
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            OpenOptions::new().create(true).append(true).open(&path).ok().map(Mutex::new)
        })
    });

    /// Write a raw ACP message to the log file.
    /// Called by the log_raw! macro.
    #[inline]
    pub fn write_raw(direction: &str, message: &impl serde::Serialize) {
        if let Some(ref file_mutex) = *RAW_LOG_FILE {
            if let Ok(mut guard) = file_mutex.lock() {
                let entry = serde_json::json!({
                    "ts": chrono::Utc::now().to_rfc3339(),
                    "dir": direction,
                    "msg": message,
                });
                if let Ok(line) = serde_json::to_string(&entry) {
                    let _ = writeln!(&mut guard, "{}", line);
                    let _ = guard.flush();
                }
            }
        }
    }
}

/// Log a raw ACP JSON-RPC message to the raw log file.
///
/// When the `acp-raw-log` feature is disabled, this macro compiles to nothing.
/// When enabled, it writes NDJSON entries to the file specified by `AH_ACP_RAW_LOG`.
///
/// # Arguments
/// * `$direction` - "recv" (from agent) or "send" (to agent)
/// * `$message` - Any type implementing `serde::Serialize`
#[cfg(feature = "acp-raw-log")]
macro_rules! log_raw {
    ($direction:expr, $message:expr) => {
        raw_log::write_raw($direction, $message)
    };
}

/// No-op when raw logging is disabled - compiles to nothing.
#[cfg(not(feature = "acp-raw-log"))]
macro_rules! log_raw {
    ($direction:expr, $message:expr) => {};
}

macro_rules! debug_note {
    ($($arg:tt)*) => {
        if std::env::var("AH_ACP_CLIENT_DEBUG").is_ok() {
            tracing::debug!($($arg)*);
        }
    };
}

/// Global flag to suppress stdout writes when TUI is active.
/// When true, write_line_stdout becomes a no-op to prevent corrupting the TUI display.
static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Best-effort write + flush so headless recorders capture output deterministically.
/// When TUI is active, this becomes a no-op to prevent display corruption.
fn write_line_stdout(line: &str) {
    if TUI_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if let Err(err) = writeln!(std::io::stdout(), "{}", line) {
        tracing::warn!(error = %err, "failed to write stdout line");
        return;
    }
    if let Err(err) = std::io::stdout().flush() {
        tracing::warn!(error = %err, "failed to flush stdout");
    }
}

/// Output handler for basic-text mode that streams text without excessive newlines.
///
/// Text is written immediately for real-time feedback, but newlines are only added
/// when transitioning between "phases" (e.g., from thought to tool use) or when
/// the source text contains explicit newlines.
struct BasicTextWriter {
    /// Whether we're currently in a thought stream (no newline yet emitted)
    in_thought_stream: bool,
}

impl BasicTextWriter {
    fn new() -> Self {
        Self {
            in_thought_stream: false,
        }
    }

    /// Write a thought chunk - streams inline without trailing newline.
    fn write_thought(&mut self, thought: &str) {
        if thought.is_empty() {
            return;
        }

        self.in_thought_stream = true;

        // Write directly without newline for streaming effect.
        // Explicit newlines in the thought text are preserved.
        use std::io::Write;
        let _ = write!(std::io::stdout(), "{}", thought);
        let _ = std::io::stdout().flush();
    }

    /// Write a non-thought event - ends any thought stream and writes with newline.
    fn write_event(&mut self, line: &str) {
        // End the thought stream with a newline if we were in one
        if self.in_thought_stream {
            use std::io::Write;
            let _ = writeln!(std::io::stdout());
            let _ = std::io::stdout().flush();
            self.in_thought_stream = false;
        }

        write_line_stdout(line);
    }

    /// Flush at end of stream - ensure we end with a newline if needed.
    fn flush(&mut self) {
        if self.in_thought_stream {
            use std::io::Write;
            let _ = writeln!(std::io::stdout());
            let _ = std::io::stdout().flush();
            self.in_thought_stream = false;
        }
    }
}

/// Format a TaskEvent as human-readable text for basic-text output mode.
///
/// This function formats non-thought TaskEvents. Thought events should be handled
/// by the `BasicTextAccumulator` to properly buffer streaming chunks.
///
/// Returns the formatted line if there is output to emit, or None for events that
/// should be skipped (e.g., debug-level events, raw ACP messages).
fn format_task_event_as_text(event: &TaskEvent) -> Option<String> {
    match event {
        TaskEvent::Thought { .. } => {
            // Thoughts are handled by BasicTextAccumulator
            None
        }
        TaskEvent::Status { status, .. } => Some(format!("[status] {}", status)),
        TaskEvent::Log {
            level,
            message,
            tool_execution_id,
            ..
        } => {
            // Skip debug/trace level logs in basic-text mode
            match level {
                ah_domain_types::LogLevel::Debug | ah_domain_types::LogLevel::Trace => None,
                _ => {
                    let prefix = tool_execution_id
                        .as_ref()
                        .map(|id| format!("[{}] ", id))
                        .unwrap_or_default();
                    let level_str = match level {
                        ah_domain_types::LogLevel::Error => "[error]",
                        ah_domain_types::LogLevel::Warn => "[warn]",
                        ah_domain_types::LogLevel::Info => "[info]",
                        ah_domain_types::LogLevel::Debug | ah_domain_types::LogLevel::Trace => "",
                    };
                    Some(format!("{} {}{}", level_str, prefix, message))
                }
            }
        }
        TaskEvent::ToolUse {
            tool_name,
            tool_args,
            status,
            ..
        } => {
            // Format tool args concisely - show just the key fields
            let args_preview = if let Some(obj) = tool_args.as_object() {
                obj.iter()
                    .take(3)
                    .map(|(k, v)| {
                        let v_str = match v {
                            serde_json::Value::String(s) => {
                                if s.len() > 50 {
                                    format!("{}...", &s[..47])
                                } else {
                                    s.clone()
                                }
                            }
                            _ => v.to_string(),
                        };
                        format!("{}={}", k, v_str)
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                tool_args.to_string()
            };
            Some(format!(
                "[tool] {} [{:?}]: {}",
                tool_name, status, args_preview
            ))
        }
        TaskEvent::ToolResult {
            tool_name,
            tool_output,
            status,
            ..
        } => {
            // Truncate long output for display
            let output_preview = if tool_output.len() > 200 {
                format!("{}... ({} bytes)", &tool_output[..197], tool_output.len())
            } else {
                tool_output.clone()
            };
            Some(format!(
                "[tool] {} completed [{:?}]: {}",
                tool_name, status, output_preview
            ))
        }
        TaskEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ..
        } => {
            let desc = description.as_ref().map(|d| format!(": {}", d)).unwrap_or_default();
            Some(format!(
                "[edit] {} (+{} -{}){}",
                file_path, lines_added, lines_removed, desc
            ))
        }
        TaskEvent::UserInput {
            author, content, ..
        } => Some(format!("[{}] {}", author, content)),
        TaskEvent::SandboxCommandStarted {
            command,
            cwd,
            execution_id,
            ..
        } => {
            let cwd_str =
                cwd.as_ref().map(|p| format!(" (in {})", p.display())).unwrap_or_default();
            Some(format!("[run] [{}] {}{}", execution_id, command, cwd_str))
        }
        TaskEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            signal,
            ..
        } => {
            let status = match (exit_code, signal) {
                (Some(code), _) => format!("exit code {}", code),
                (None, Some(sig)) => format!("killed by signal {}", sig),
                (None, None) => "unknown status".to_string(),
            };
            Some(format!("[done] [{}] {}", execution_id, status))
        }
        TaskEvent::RawAcpMessage { .. } => {
            // Raw ACP messages are typically only relevant for debugging/passthrough
            // Skip in basic-text mode
            None
        }
        TaskEvent::WorkspaceInfo {
            workspace_path,
            working_copy_mode,
            fs_snapshot_provider,
            ..
        } => Some(format!(
            "[workspace] {} ({}:{})",
            workspace_path, fs_snapshot_provider, working_copy_mode
        )),
    }
}

/// Config passed from CLI/AgentLaunchConfig.
#[derive(Debug, Clone)]
pub struct AcpClientConfig {
    pub acp_command: AcpLaunchCommand,
    pub prompt: Option<String>,
    /// Non-interactive mode: exit after first agent turn completes without
    /// allowing follow-up prompts. When combined with TUI mode, hides the task
    /// entry card and shows only agent activity rows.
    pub non_interactive: bool,
    /// Output format controlling how the agent output is presented.
    /// - `Text`: Full animated TUI with agent activity rows (default)
    /// - `Json`: JSON-only output, no TUI
    /// - `StreamJson`: Newline-delimited JSON events, no TUI
    /// - `BasicText`: Simple text output without TUI animations
    pub output_format: ah_domain_types::OutputFormat,
    /// Session-specific HOME directory for the ACP agent.
    ///
    /// HOME Modification Policy:
    /// - `ah tui acp-client` (this process) NEVER modifies its own HOME - it inherits
    ///   the user's HOME to discover its configuration files.
    /// - The actual ACP agent binary (e.g., claude-code-acp, codex-acp) spawned by this
    ///   process will have HOME set to `session_home` if provided, enabling credential
    ///   isolation per session.
    ///
    /// This policy is documented in specs/Public/Credentials-Management.md.
    pub session_home: Option<PathBuf>,
}

/// Very small TaskManager stub to satisfy the Agent Activity loop.
struct NullTaskManager {
    tx: tokio::sync::broadcast::Sender<TaskEvent>,
}

impl NullTaskManager {
    fn new() -> Arc<Self> {
        let (tx, _rx) = tokio::sync::broadcast::channel(1);
        Arc::new(Self { tx })
    }
}

#[async_trait::async_trait]
impl TaskManager for NullTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {
        // Null task manager doesn't need to store MCP config path
    }

    async fn launch_task(&self, _params: TaskLaunchParams) -> TaskLaunchResult {
        TaskLaunchResult::Failure {
            error: "task launching not supported in ACP client stub".into(),
        }
    }

    fn task_events_receiver(&self, _task_id: &str) -> tokio::sync::broadcast::Receiver<TaskEvent> {
        self.tx.subscribe()
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        (Vec::new(), Vec::new())
    }

    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[ah_domain_types::AgentChoice],
    ) -> SaveDraftResult {
        SaveDraftResult::Failure {
            error: "draft saving not supported in ACP client stub".into(),
        }
    }

    fn description(&self) -> &str {
        "null-task-manager"
    }
}

/// Translate ACP content into plain text for a lightweight UI row.
fn content_to_text(content: &acp::ContentBlock) -> String {
    match content {
        acp::ContentBlock::Text(t) => t.text.clone(),
        acp::ContentBlock::Image(_) => "<image>".into(),
        acp::ContentBlock::Audio(_) => "<audio>".into(),
        acp::ContentBlock::ResourceLink(link) => link.uri.clone(),
        acp::ContentBlock::Resource(_) => "<resource>".into(),
    }
}

fn diff_stats(old: Option<&str>, new: &str) -> (usize, usize) {
    let old_text = old.unwrap_or("");
    let diff = TextDiff::from_lines(old_text, new);
    let mut added = 0usize;
    let mut removed = 0usize;
    for change in diff.iter_all_changes() {
        let line_count = change.value().lines().count();
        match change.tag() {
            ChangeTag::Insert => added = added.saturating_add(line_count),
            ChangeTag::Delete => removed = removed.saturating_add(line_count),
            ChangeTag::Equal => {}
        }
    }
    (added, removed)
}

fn format_plan(plan: &acp::Plan) -> String {
    if plan.entries.is_empty() {
        return "Plan: empty".into();
    }
    let mut parts = Vec::new();
    for (idx, entry) in plan.entries.iter().enumerate() {
        let status = match entry.status {
            acp::PlanEntryStatus::Pending => "pending",
            acp::PlanEntryStatus::InProgress => "doing",
            acp::PlanEntryStatus::Completed => "done",
        };
        parts.push(format!("{}: {} ({status})", idx + 1, entry.content));
    }
    format!(
        "Plan ({} steps) → {}",
        plan.entries.len(),
        parts.join(" | ")
    )
}

/// Convert ACP tool call status to domain ToolStatus, using the shared translation
/// utility from ah-acp-bridge. Handles None/Pending/InProgress as Started.
fn tool_status_from_acp(status: Option<acp::ToolCallStatus>) -> ToolStatus {
    match status {
        Some(status) => ah_acp_bridge::translation::map_tool_status(&status),
        None => ToolStatus::Started,
    }
}

/// Minimal Client implementation that collects updates into activity rows.
#[derive(Clone)]
struct UiClient {
    #[allow(dead_code)]
    start: Instant,
    /// Sends activity rows directly to the TUI via crossbeam channel.
    /// Crossbeam send is non-blocking for unbounded channels, so it works
    /// from any context (sync or async) without needing a bridge thread.
    tx: crossbeam_channel::Sender<AgentActivityRow>,
    terminals: Rc<RefCell<HashMap<String, LocalTerminalState>>>,
    task_events: Rc<RefCell<Option<tokio::sync::mpsc::UnboundedSender<TaskEvent>>>>,
    cmdtrace: Option<CmdtraceEnv>,
    /// Becomes true once we observe a completed tool call so the driver can
    /// wind down the ACP child deterministically (avoids recorder timeouts).
    tool_completed: Rc<RefCell<bool>>,
    /// Accumulates streaming thought chunks into a single thought.
    /// When a non-thought event arrives, the accumulated thought is flushed.
    /// Only used in TUI mode; non-TUI modes emit thoughts immediately.
    pending_thought: Rc<RefCell<String>>,
    /// Whether to accumulate thoughts (TUI mode) or emit immediately (non-TUI modes).
    /// In TUI mode, thoughts are accumulated and displayed as a single row.
    /// In other modes (JSON, BasicText), thoughts are emitted immediately for streaming.
    accumulate_thoughts: bool,
}

#[derive(Debug)]
struct LocalTerminalState {
    output: String,
    truncated: bool,
    exit_status: Option<acp::TerminalExitStatus>,
    output_limit: Option<u64>,
    child: Option<tokio::process::Child>,
}

impl UiClient {
    fn emit(&self, row: AgentActivityRow) {
        tracing::debug!(row_type = ?std::mem::discriminant(&row), "Emitting AgentActivityRow to TUI");
        let _ = self.tx.send(row);
    }

    /// Flushes any accumulated thought content as a single AgentThought row.
    /// Call this before emitting non-thought events to ensure thoughts are complete.
    fn flush_pending_thought(&self) {
        let mut pending = self.pending_thought.borrow_mut();
        if !pending.is_empty() {
            let thought = std::mem::take(&mut *pending);
            self.emit(AgentActivityRow::AgentThought {
                thought: thought.clone(),
            });
            self.emit_task_event(TaskEvent::Thought {
                thought,
                reasoning: None,
                ts: chrono::Utc::now(),
            });
        }
    }

    /// Appends content to the pending thought buffer.
    /// The thought will be emitted when flush_pending_thought is called
    /// or when a non-thought event arrives.
    fn append_thought(&self, content: &str) {
        self.pending_thought.borrow_mut().push_str(content);
    }

    /// Emits a thought chunk immediately without accumulating.
    /// Used for non-TUI modes where streaming output is desired.
    fn emit_thought_immediately(&self, content: &str) {
        if !content.is_empty() {
            self.emit(AgentActivityRow::AgentThought {
                thought: content.to_string(),
            });
            self.emit_task_event(TaskEvent::Thought {
                thought: content.to_string(),
                reasoning: None,
                ts: chrono::Utc::now(),
            });
        }
    }

    /// Handles a thought chunk based on the output mode.
    /// In TUI mode, accumulates the thought. In other modes, emits immediately.
    fn handle_thought_chunk(&self, content: &str) {
        if self.accumulate_thoughts {
            self.append_thought(content);
        } else {
            self.emit_thought_immediately(content);
        }
    }

    fn attach_task_event_sender(&self, sender: tokio::sync::mpsc::UnboundedSender<TaskEvent>) {
        self.task_events.borrow_mut().replace(sender);
    }

    fn emit_task_event(&self, event: TaskEvent) {
        if let Some(tx) = self.task_events.borrow().as_ref() {
            debug_note!("task event emitted: {:?}", event);
            let _ = tx.send(event);
        }
    }

    fn emit_locations(&self, locations: &[acp::ToolCallLocation]) {
        for loc in locations {
            let range = loc.line.map(|ln| format!("line {ln}"));
            self.emit(AgentActivityRow::AgentRead {
                file_path: loc.path.display().to_string(),
                range,
            });
        }
    }

    fn emit_diff_row(&self, diff: &acp::Diff) {
        let (added, removed) = self.emit_file_edit_event(diff);
        if diff.new_text.is_empty() && diff.old_text.is_some() {
            self.emit(AgentActivityRow::AgentDeleted {
                file_path: diff.path.display().to_string(),
                lines_removed: removed,
            });
        } else {
            self.emit(AgentActivityRow::AgentEdit {
                file_path: diff.path.display().to_string(),
                lines_added: added,
                lines_removed: removed,
                description: None,
            });
        }
    }

    fn emit_tool_use(
        &self,
        id: &acp::ToolCallId,
        title: &str,
        status: Option<acp::ToolCallStatus>,
        last_line: Option<String>,
    ) {
        self.emit(AgentActivityRow::ToolUse {
            tool_name: title.to_string(),
            tool_execution_id: id.to_string(),
            last_line,
            completed: matches!(
                status,
                Some(acp::ToolCallStatus::Completed) | Some(acp::ToolCallStatus::Failed)
            ),
            status: tool_status_from_acp(status),
            pipeline: None,
        });
    }

    fn emit_file_edit_event(&self, diff: &acp::Diff) -> (usize, usize) {
        let (added, removed) = diff_stats(diff.old_text.as_deref(), diff.new_text.as_str());
        self.emit_task_event(TaskEvent::FileEdit {
            file_path: diff.path.display().to_string(),
            lines_added: added,
            lines_removed: removed,
            description: None,
            ts: Utc::now(),
        });
        (added, removed)
    }

    fn emit_tool_use_event(
        &self,
        id: &acp::ToolCallId,
        title: &str,
        status: ToolStatus,
        content: Option<String>,
    ) {
        let args = content.map(|c| json!({ "content": c })).unwrap_or_else(|| json!({}));
        self.emit_task_event(TaskEvent::ToolUse {
            tool_name: title.to_string(),
            tool_args: args,
            tool_execution_id: id.to_string(),
            status,
            ts: Utc::now(),
        });
    }

    fn emit_tool_result_event(
        &self,
        id: &acp::ToolCallId,
        title: &str,
        status: ToolStatus,
        output: Option<String>,
    ) {
        if matches!(status, ToolStatus::Completed) {
            *self.tool_completed.borrow_mut() = true;
        }

        self.emit_task_event(TaskEvent::ToolResult {
            tool_name: title.to_string(),
            tool_output: output.unwrap_or_default(),
            tool_execution_id: id.to_string(),
            status,
            ts: Utc::now(),
        });
    }
}

#[async_trait::async_trait(?Send)]
impl acp::Client for UiClient {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> anyhow::Result<acp::RequestPermissionResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        tracing::debug!(
            tool_call_id = %args.tool_call.id.0,
            tool_title = ?args.tool_call.fields.title,
            options_count = args.options.len(),
            "ACP request_permission received"
        );
        self.emit_task_event(TaskEvent::Log {
            level: LogLevel::Info,
            message: format!(
                "permission requested for tool {} (auto-allow)",
                args.tool_call.id.0
            ),
            tool_execution_id: Some(args.tool_call.id.0.to_string()),
            ts: Utc::now(),
        });
        let response = acp::RequestPermissionResponse {
            outcome: acp::RequestPermissionOutcome::Selected {
                option_id: acp::PermissionOptionId("allow".into()),
            },
            meta: None,
        };
        tracing::debug!(
            tool_call_id = %args.tool_call.id.0,
            "ACP request_permission response: auto-allow"
        );
        Ok(response)
    }

    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> anyhow::Result<acp::WriteTextFileResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        tracing::debug!(
            path = %args.path.display(),
            content_len = args.content.len(),
            "ACP write_text_file received"
        );
        let path = args.path;
        let new_content = args.content;
        let previous = tokio::fs::read_to_string(&path).await.unwrap_or_default();
        tokio::fs::create_dir_all(
            path.parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
        )
        .await
        .ok();
        tokio::fs::write(&path, &new_content)
            .await
            .map_err(|_| acp::Error::internal_error())?;
        let (added, removed) = diff_stats(Some(previous.as_str()), &new_content);
        tracing::debug!(
            path = %path.display(),
            lines_added = added,
            lines_removed = removed,
            "ACP write_text_file completed"
        );
        self.emit_task_event(TaskEvent::FileEdit {
            file_path: path.display().to_string(),
            lines_added: added,
            lines_removed: removed,
            description: None,
            ts: Utc::now(),
        });
        Ok(acp::WriteTextFileResponse { meta: None })
    }

    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> anyhow::Result<acp::ReadTextFileResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        tracing::debug!(
            path = %args.path.display(),
            "ACP read_text_file received"
        );
        let data = tokio::fs::read_to_string(&args.path)
            .await
            .map_err(|_| acp::Error::internal_error())?;
        tracing::debug!(
            path = %args.path.display(),
            content_len = data.len(),
            "ACP read_text_file completed"
        );
        Ok(acp::ReadTextFileResponse {
            content: data,
            meta: None,
        })
    }

    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic
        tracing::debug!(request = ?args, "ACP create_terminal");
        // Prefer running commands through the command-trace passthrough wrapper when
        // recorder sockets are present so `show-sandbox-execution` can observe the
        // PTY output. If the environment is not configured for passthrough, fall back
        // to the direct spawn used in the initial scaffold.
        if args.command.contains(' ') && args.args.is_empty() {
            return Err(acp::Error::new((
                1,
                "invalid command: spaces present but args missing; provide command + args separately"
                    .into(),
            )));
        }

        let in_recording = std::env::var("AH_TASK_MANAGER_SOCKET").is_ok();
        let mut cmd = if in_recording {
            None
        } else {
            build_passthrough_wrapped_command(&args, self.cmdtrace.as_ref())
        }
        .unwrap_or_else(|| {
            let mut direct = Command::new(&args.command);
            direct.args(&args.args);
            if let Some(cwd) = &args.cwd {
                direct.current_dir(cwd);
            }
            for env in &args.env {
                direct.env(&env.name, &env.value);
            }
            if let Some(trace) = &self.cmdtrace {
                trace.apply_to(&mut direct);
            }
            direct
        });

        if let Some(trace) = &self.cmdtrace {
            trace.apply_to(&mut cmd);
        }

        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|_| acp::Error::internal_error())?;

        let stdout = child.stdout.take().ok_or_else(acp::Error::internal_error)?;
        let stderr = child.stderr.take().ok_or_else(acp::Error::internal_error)?;

        let id = Uuid::new_v4().to_string();
        let output_limit = args.output_byte_limit;
        let state = LocalTerminalState {
            output: String::new(),
            truncated: false,
            exit_status: None,
            output_limit,
            child: Some(child),
        };
        let terminals = self.terminals.clone();
        {
            terminals.borrow_mut().insert(id.clone(), state);
        }

        // Wait for process exit and record status
        let terminals_clone = self.terminals.clone();
        let id_wait = id.clone();
        tokio::task::spawn_local(async move {
            let mut child_opt = {
                let mut map = terminals_clone.borrow_mut();
                map.get_mut(&id_wait).and_then(|t| t.child.take())
            };
            if let Some(mut child) = child_opt.take() {
                if let Ok(status) = child.wait().await {
                    let exit = acp::TerminalExitStatus {
                        exit_code: status.code().map(|c| c as u32),
                        signal: None,
                        meta: None,
                    };
                    let mut map = terminals_clone.borrow_mut();
                    if let Some(t) = map.get_mut(&id_wait) {
                        t.exit_status = Some(exit);
                    }
                }
            }
        });

        // Consume stdout asynchronously
        let terminals_clone = self.terminals.clone();
        let id_out = id.clone();
        tokio::task::spawn_local(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut map = terminals_clone.borrow_mut();
                if let Some(t) = map.get_mut(&id_out) {
                    t.output.push_str(&line);
                    t.output.push('\n');
                    if let Some(limit) = t.output_limit {
                        let bytes = t.output.as_bytes();
                        if bytes.len() > limit as usize {
                            let excess = bytes.len() - limit as usize;
                            let mut drop_len = 0;
                            for ch in t.output.chars() {
                                if drop_len >= excess {
                                    break;
                                }
                                drop_len += ch.len_utf8();
                            }
                            t.output.drain(..drop_len);
                            t.truncated = true;
                        }
                    }
                }
            }
        });

        // Consume stderr asynchronously
        let terminals_clone = self.terminals.clone();
        let id_err = id.clone();
        tokio::task::spawn_local(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut map = terminals_clone.borrow_mut();
                if let Some(t) = map.get_mut(&id_err) {
                    t.output.push_str(&line);
                    t.output.push('\n');
                    if let Some(limit) = t.output_limit {
                        let bytes = t.output.as_bytes();
                        if bytes.len() > limit as usize {
                            let excess = bytes.len() - limit as usize;
                            let mut drop_len = 0;
                            for ch in t.output.chars() {
                                if drop_len >= excess {
                                    break;
                                }
                                drop_len += ch.len_utf8();
                            }
                            t.output.drain(..drop_len);
                            t.truncated = true;
                        }
                    }
                }
            }
        });

        Ok(acp::CreateTerminalResponse {
            terminal_id: acp::TerminalId(id.into()),
            meta: None,
        })
    }

    async fn terminal_output(
        &self,
        args: acp::TerminalOutputRequest,
    ) -> anyhow::Result<acp::TerminalOutputResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic
        tracing::debug!(request = ?args, "ACP terminal_output");
        let map = self.terminals.borrow();
        let id = args.terminal_id.0.as_ref();
        if let Some(t) = map.get(id) {
            Ok(acp::TerminalOutputResponse {
                output: t.output.clone(),
                truncated: t.truncated,
                exit_status: t.exit_status.clone(),
                meta: None,
            })
        } else {
            Err(acp::Error::method_not_found())
        }
    }

    async fn release_terminal(
        &self,
        args: acp::ReleaseTerminalRequest,
    ) -> anyhow::Result<acp::ReleaseTerminalResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic
        tracing::debug!(request = ?args, "ACP release_terminal");
        let id = args.terminal_id.0.clone();
        let state = {
            let mut map = self.terminals.borrow_mut();
            map.remove(id.as_ref())
        };

        if let Some(mut t) = state {
            if let Some(mut child) = t.child.take() {
                let _ = child.kill().await;
            }
        }
        Ok(acp::ReleaseTerminalResponse::default())
    }

    async fn wait_for_terminal_exit(
        &self,
        args: acp::WaitForTerminalExitRequest,
    ) -> anyhow::Result<acp::WaitForTerminalExitResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic
        tracing::debug!(request = ?args, "ACP wait_for_terminal_exit");
        let id = args.terminal_id.0.clone();
        let (child_opt, prior_exit) = {
            let mut map = self.terminals.borrow_mut();
            match map.get_mut(id.as_ref()) {
                Some(t) => (t.child.take(), t.exit_status.clone()),
                None => (None, None),
            }
        };

        let exit_status = if let Some(mut child) = child_opt {
            if let Ok(status) = child.wait().await {
                let exit = acp::TerminalExitStatus {
                    exit_code: status.code().map(|c| c as u32),
                    signal: None,
                    meta: None,
                };
                let mut map = self.terminals.borrow_mut();
                if let Some(t) = map.get_mut(id.as_ref()) {
                    t.exit_status = Some(exit.clone());
                }
                Some(exit)
            } else {
                None
            }
        } else {
            prior_exit
        };

        let exit_status = exit_status
            .ok_or_else(|| acp::Error::new((1, "terminal not found or running".into())))?;
        Ok(acp::WaitForTerminalExitResponse {
            exit_status,
            meta: None,
        })
    }

    async fn kill_terminal_command(
        &self,
        args: acp::KillTerminalCommandRequest,
    ) -> anyhow::Result<acp::KillTerminalCommandResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic
        tracing::debug!(request = ?args, "ACP kill_terminal_command");
        let id = args.terminal_id.0.clone();
        let state = {
            let mut map = self.terminals.borrow_mut();
            map.remove(id.as_ref())
        };

        if let Some(mut t) = state {
            if let Some(mut child) = t.child.take() {
                let _ = child.kill().await;
                t.exit_status = Some(acp::TerminalExitStatus {
                    exit_code: None,
                    signal: Some("SIGKILL".into()),
                    meta: None,
                });
            }
            // Reinsert updated state so terminal_output can still read it.
            self.terminals.borrow_mut().insert(id.as_ref().to_string(), t);
        }
        Ok(acp::KillTerminalCommandResponse::default())
    }

    async fn session_notification(
        &self,
        args: acp::SessionNotification,
    ) -> anyhow::Result<(), acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic - log the full update for debugging
        tracing::debug!(
            session_id = %args.session_id.0,
            update = ?args.update,
            "ACP session_notification"
        );
        match args.update {
            acp::SessionUpdate::AgentMessageChunk { ref content }
            | acp::SessionUpdate::AgentThoughtChunk { ref content } => {
                // Handle thought chunks based on output mode:
                // - TUI mode: accumulate for a single row display
                // - Non-TUI modes: emit immediately for streaming output
                let text = content_to_text(content);
                self.handle_thought_chunk(&text);
            }
            acp::SessionUpdate::UserMessageChunk { ref content } => {
                // Flush any pending thought before emitting user input
                self.flush_pending_thought();
                let text = content_to_text(content);
                self.emit(AgentActivityRow::UserInput {
                    author: "user".into(),
                    content: text.clone(),
                    confirmed: true,
                    timestamp: Instant::now(),
                });
                self.emit_task_event(TaskEvent::UserInput {
                    author: "user".into(),
                    content: text,
                    ts: Utc::now(),
                });
            }
            acp::SessionUpdate::ToolCall(ref call) => {
                // Flush any pending thought before emitting tool call
                self.flush_pending_thought();
                let last_line = call.content.iter().find_map(|c| match c {
                    acp::ToolCallContent::Content { content } => Some(content_to_text(content)),
                    acp::ToolCallContent::Diff { diff } => {
                        self.emit_diff_row(diff);
                        None
                    }
                    acp::ToolCallContent::Terminal { terminal_id } => {
                        Some(format!("Terminal {} attached", terminal_id.0))
                    }
                });

                if let Some(raw_cmd) =
                    call.raw_input.as_ref().and_then(|v| v.get("cmd")).and_then(|c| c.as_str())
                {
                    write_line_stdout(raw_cmd);
                }

                for content in &call.content {
                    if let acp::ToolCallContent::Content {
                        content: acp::ContentBlock::Text(t),
                    } = content
                    {
                        write_line_stdout(&t.text);
                    }
                }

                self.emit_locations(&call.locations);
                self.emit_tool_use(&call.id, &call.title, Some(call.status), last_line);
                self.emit_tool_use_event(
                    &call.id,
                    &call.title,
                    tool_status_from_acp(Some(call.status)),
                    call.content.iter().find_map(|c| match c {
                        acp::ToolCallContent::Content { content } => Some(content_to_text(content)),
                        acp::ToolCallContent::Diff { .. } => None,
                        acp::ToolCallContent::Terminal { terminal_id } => {
                            Some(format!("Terminal {} attached", terminal_id.0))
                        }
                    }),
                );
            }
            acp::SessionUpdate::ToolCallUpdate(ref update) => {
                // Flush any pending thought before emitting tool update
                self.flush_pending_thought();
                if let Some(locs) = update.fields.locations.as_ref() {
                    self.emit_locations(locs);
                }

                if let Some(content) = update.fields.content.as_ref() {
                    for c in content {
                        match c {
                            acp::ToolCallContent::Content { .. } => {}
                            acp::ToolCallContent::Diff { diff } => self.emit_diff_row(diff),
                            acp::ToolCallContent::Terminal { terminal_id } => {
                                self.emit(AgentActivityRow::AgentThought {
                                    thought: format!("Terminal {} streaming", terminal_id.0),
                                })
                            }
                        }
                    }
                }

                if let Some(raw_cmd) = update
                    .fields
                    .raw_input
                    .as_ref()
                    .and_then(|v| v.get("cmd"))
                    .and_then(|c| c.as_str())
                {
                    write_line_stdout(raw_cmd);
                }
                if let Some(content) = update.fields.content.as_ref() {
                    for c in content {
                        if let acp::ToolCallContent::Content {
                            content: acp::ContentBlock::Text(t),
                        } = c
                        {
                            write_line_stdout(&t.text);
                        }
                    }
                }

                let last_line =
                    update.fields.content.as_ref().and_then(|c| c.first()).map(|content| {
                        match content {
                            acp::ToolCallContent::Content { content } => content_to_text(content),
                            acp::ToolCallContent::Diff { diff } => {
                                format!("Edited {}", diff.path.display())
                            }
                            acp::ToolCallContent::Terminal { terminal_id } => {
                                format!("Terminal {}", terminal_id.0)
                            }
                        }
                    });

                self.emit_tool_use(
                    &update.id,
                    &update.fields.title.clone().unwrap_or_else(|| "tool".into()),
                    update.fields.status,
                    last_line,
                );

                if let Some(status) = update.fields.status {
                    let status_mapped = tool_status_from_acp(Some(status));
                    self.emit_tool_result_event(
                        &update.id,
                        &update.fields.title.clone().unwrap_or_else(|| "tool".into()),
                        status_mapped,
                        update.fields.content.as_ref().and_then(|c| c.first()).map(|content| {
                            match content {
                                acp::ToolCallContent::Content { content } => {
                                    content_to_text(content)
                                }
                                acp::ToolCallContent::Diff { diff } => {
                                    format!("Edited {}", diff.path.display())
                                }
                                acp::ToolCallContent::Terminal { terminal_id } => {
                                    format!("Terminal {}", terminal_id.0)
                                }
                            }
                        }),
                    );
                }

                if matches!(update.fields.status, Some(acp::ToolCallStatus::Failed)) {
                    if let Some(acp::ToolCallContent::Content { content }) =
                        update.fields.content.as_ref().and_then(|c| c.first())
                    {
                        self.emit(AgentActivityRow::AgentThought {
                            thought: format!(
                                "Tool {} failed: {}",
                                update.id.0,
                                content_to_text(content)
                            ),
                        });
                    }
                }
            }
            acp::SessionUpdate::Plan(ref plan) => {
                // Flush any pending thought before emitting plan
                self.flush_pending_thought();
                let text = format_plan(plan);
                self.emit(AgentActivityRow::AgentThought {
                    thought: text.clone(),
                });
                self.emit_task_event(TaskEvent::Thought {
                    thought: text,
                    reasoning: None,
                    ts: Utc::now(),
                });
            }
            acp::SessionUpdate::CurrentModeUpdate {
                ref current_mode_id,
            } => {
                // Flush any pending thought before emitting mode update
                self.flush_pending_thought();
                let thought = format!("Mode: {current_mode_id}");
                self.emit(AgentActivityRow::AgentThought {
                    thought: thought.clone(),
                });
                self.emit_task_event(TaskEvent::Log {
                    level: LogLevel::Info,
                    message: thought,
                    tool_execution_id: None,
                    ts: Utc::now(),
                });
            }
            acp::SessionUpdate::AvailableCommandsUpdate { .. } => {
                // Currently unused - commands are handled elsewhere
            }
        }
        Ok(())
    }

    async fn ext_method(&self, args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic
        tracing::debug!(request = ?args, "ACP ext_method");
        Err(acp::Error::method_not_found())
    }

    async fn ext_notification(&self, args: acp::ExtNotification) -> Result<(), acp::Error> {
        // Raw JSON log for debugging ACP traffic (when feature enabled)
        log_raw!("recv", &args);
        // Single debug log for raw ACP traffic
        tracing::debug!(notification = ?args, "ACP ext_notification");
        Ok(())
    }
}

/// Build a recorder-wrapped command (`ah agent record --passthrough ...`) when
/// command-trace sockets are available in the environment. This mirrors the
/// shim rewrite described in Command-Execution-Tracing.md so ACP-driven tool
/// runs participate in the same tracing pipeline. Falls back to `None` when
/// required environment variables are missing.
fn build_passthrough_wrapped_command(
    args: &acp::CreateTerminalRequest,
    trace_env: Option<&CmdtraceEnv>,
) -> Option<Command> {
    // When the command already contains spaces (e.g., follower strings), avoid wrapping so the
    // shell-based fallback can execute the actual payload safely.
    if args.command.contains(' ') {
        return None;
    }

    let trace = trace_env.cloned().or_else(CmdtraceEnv::detect)?;

    let rendered_cmd = render_cmd_string(&args.command, &args.args);

    let mut cmd = Command::new(&trace.ah_path);
    cmd.arg("agent")
        .arg("record")
        .arg("--passthrough")
        .arg("--cmd")
        .arg(&rendered_cmd)
        .arg("--session-socket")
        .arg(&trace.session_socket);

    if let Some(parent) = trace.parent_socket.as_ref() {
        cmd.arg("--parent-recorder-socket").arg(parent);
    }

    cmd.arg("--").arg(&args.command).args(&args.args);

    if let Some(cwd) = &args.cwd {
        cmd.current_dir(cwd);
    }

    for env in &args.env {
        cmd.env(&env.name, &env.value);
    }

    // Prevent recursion if the passthrough shim is also injected downstream.
    cmd.env("AH_CMDTRACE_SKIP_REWRITE", "1");
    cmd.env("AH_CMDTRACE_AH_PATH", &trace.ah_path);
    cmd.env("AH_CMDTRACE_SESSION_SOCKET", &trace.session_socket);
    if let Some(parent) = &trace.parent_socket {
        cmd.env("AH_CMDTRACE_PARENT_SOCKET", parent);
    }

    Some(cmd)
}

/// Captured command-trace environment used to keep upstream/downstream tracing
/// on the same sockets when Harbor acts as both ACP client and server.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CmdtraceEnv {
    session_socket: String,
    parent_socket: Option<String>,
    ah_path: String,
}

impl CmdtraceEnv {
    fn detect() -> Option<Self> {
        let session_socket = std::env::var("AH_CMDTRACE_SESSION_SOCKET").ok()?;
        if !Path::new(&session_socket).exists() {
            tracing::warn!(
                path = %session_socket,
                "AH_CMDTRACE_SESSION_SOCKET set but socket is missing; disabling passthrough"
            );
            return None;
        }
        let parent_socket = std::env::var("AH_CMDTRACE_PARENT_SOCKET").ok();
        let ah_path = std::env::var("AH_CMDTRACE_AH_PATH")
            .ok()
            .or_else(|| {
                std::env::current_exe().ok().and_then(|p| p.to_str().map(|s| s.to_string()))
            })
            .unwrap_or_else(|| "ah".to_string());

        Some(Self {
            session_socket,
            parent_socket,
            ah_path,
        })
    }

    fn apply_to(&self, cmd: &mut Command) {
        cmd.env("AH_CMDTRACE_SESSION_SOCKET", &self.session_socket);
        if let Some(parent) = &self.parent_socket {
            cmd.env("AH_CMDTRACE_PARENT_SOCKET", parent);
        }
        cmd.env("AH_CMDTRACE_AH_PATH", &self.ah_path);
        // Force passthrough rewrite so downstream launches share the recorder
        // sockets; the shim drops the flag for grandchildren after the first use.
        cmd.env("AH_CMDTRACE_PASSTHROUGH", "1");
    }
}

fn render_cmd_string(cmd: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(shell_escape(cmd));
    parts.extend(args.iter().map(|a| shell_escape(a)));
    parts.join(" ")
}

fn shell_escape(input: &str) -> String {
    if input
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.' || c == '/')
    {
        input.to_string()
    } else {
        let escaped = input.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{}\"", escaped)
    }
}

fn task_event_to_session_event(_session_id: &str, event: &TaskEvent) -> Option<SessionEvent> {
    match event {
        TaskEvent::Thought {
            thought,
            reasoning,
            ts,
        } => Some(SessionEvent::thought(
            thought.clone(),
            reasoning.clone(),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::Status { status, ts } => Some(SessionEvent::status(
            map_task_state(status),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::Log {
            level,
            message,
            tool_execution_id,
            ts,
        } => Some(SessionEvent::log(
            map_log_level(level),
            message.clone(),
            tool_execution_id.clone(),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ts,
        } => Some(SessionEvent::tool_use(
            tool_name.clone(),
            tool_args.to_string(),
            tool_execution_id.clone(),
            map_tool_status(status),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::ToolResult {
            tool_name,
            tool_output,
            tool_execution_id,
            status,
            ts,
        } => Some(SessionEvent::tool_result(
            tool_name.clone(),
            tool_output.clone(),
            tool_execution_id.clone(),
            map_tool_status(status),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ts,
        } => Some(SessionEvent::file_edit(
            file_path.clone(),
            *lines_added,
            *lines_removed,
            description.clone(),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::UserInput { .. } => None,
        TaskEvent::SandboxCommandStarted {
            execution_id,
            command,
            ts,
            ..
        } => Some(SessionEvent::log(
            SessionLogLevel::Info,
            format!("[sandbox] Starting {}: {}", execution_id, command),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ts,
            ..
        } => Some(SessionEvent::log(
            SessionLogLevel::Info,
            format!(
                "[sandbox] Completed {}: exit code {:?}",
                execution_id, exit_code
            ),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        TaskEvent::RawAcpMessage { .. } => None,
        TaskEvent::WorkspaceInfo {
            workspace_path,
            working_copy_mode,
            fs_snapshot_provider,
            ts,
            ..
        } => Some(SessionEvent::log(
            SessionLogLevel::Info,
            format!(
                "[workspace] {} ({}:{})",
                workspace_path, fs_snapshot_provider, working_copy_mode
            ),
            None,
            ts.timestamp_millis() as u64,
        )),
    }
}

fn map_task_state(state: &TaskState) -> SessionStatus {
    match state {
        TaskState::Draft => SessionStatus::Queued,
        TaskState::Queued => SessionStatus::Queued,
        TaskState::Provisioning => SessionStatus::Provisioning,
        TaskState::Running => SessionStatus::Running,
        TaskState::Pausing => SessionStatus::Pausing,
        TaskState::Paused => SessionStatus::Paused,
        TaskState::Resuming => SessionStatus::Resuming,
        TaskState::Stopping => SessionStatus::Stopping,
        TaskState::Stopped => SessionStatus::Stopped,
        TaskState::Completed => SessionStatus::Completed,
        TaskState::Failed => SessionStatus::Failed,
        TaskState::Cancelled => SessionStatus::Cancelled,
        TaskState::Merged => SessionStatus::Completed,
    }
}

fn map_log_level(level: &LogLevel) -> SessionLogLevel {
    match level {
        LogLevel::Error => SessionLogLevel::Error,
        LogLevel::Warn => SessionLogLevel::Warn,
        LogLevel::Info => SessionLogLevel::Info,
        LogLevel::Debug => SessionLogLevel::Debug,
        LogLevel::Trace => SessionLogLevel::Debug,
    }
}

fn map_tool_status(status: &ToolStatus) -> SessionToolStatus {
    match status {
        ToolStatus::Started => SessionToolStatus::Started,
        ToolStatus::Completed => SessionToolStatus::Completed,
        ToolStatus::Failed => SessionToolStatus::Failed,
    }
}

async fn spawn_task_event_forwarder(
    socket_path: String,
    session_id: String,
) -> Option<tokio::sync::mpsc::UnboundedSender<TaskEvent>> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TaskEvent>();

    tokio::spawn(async move {
        match UnixStream::connect(&socket_path).await {
            Ok(stream) => {
                let (mut reader, mut writer) = stream.into_split();
                let len = session_id.len() as u32;
                if writer.write_all(&len.to_le_bytes()).await.is_err()
                    || writer.write_all(session_id.as_bytes()).await.is_err()
                {
                    tracing::warn!("task-event forwarder failed to send session id handshake");
                    return;
                }

                tokio::spawn(async move {
                    loop {
                        match TaskManagerMessage::read_from(&mut reader).await {
                            Ok(_) => continue,
                            Err(err) => {
                                tracing::debug!(
                                    error = %err,
                                    "task-event forwarder reader ended"
                                );
                                break;
                            }
                        }
                    }
                });

                while let Some(event) = rx.recv().await {
                    if let Some(session_event) = task_event_to_session_event(&session_id, &event) {
                        let msg = TaskManagerMessage::SessionEvent(session_event);
                        if let Err(err) = msg.write_to(&mut writer).await {
                            tracing::warn!(error = %err, "failed to forward task event");
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %socket_path,
                    error = %err,
                    "task-event forwarder could not connect to task manager socket"
                );
            }
        }
    });

    Some(tx)
}

/// Run an ACP client session and replay the collected activity in the TUI.
pub async fn run_acp_client(config: AcpClientConfig) -> anyhow::Result<()> {
    // Avoid job-control stop signals when running in headless/test environments where the
    // process may not own the controlling TTY (e.g., `cargo test` with piped stdio).
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::signal(libc::SIGTTIN, libc::SIG_IGN);
    }

    // Test/watchdog helper: when set, hard-exit after the given duration to
    // prevent harness timeouts while we stabilize ACP client lifecycle inside
    // the recorder. This is only enabled in tests via an explicit env var.
    if let Some(ms) = std::env::var("AH_ACP_CLIENT_TEST_WATCHDOG_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            tracing::warn!(
                "AH_ACP_CLIENT_TEST_WATCHDOG_MS triggered at {}ms; forcing exit",
                ms
            );
            std::process::exit(0);
        });
    }

    // Use crossbeam channel for activity rows - this allows direct communication
    // with the TUI's blocking select loop without needing a bridge thread.
    let (activity_tx, activity_rx) = crossbeam_channel::unbounded::<AgentActivityRow>();
    let (prompt_tx, mut prompt_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (task_event_tx, mut task_event_rx) = tokio::sync::mpsc::unbounded_channel::<TaskEvent>();
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel::<()>();

    // Extract config values early so we can use them for child process setup.
    let is_non_interactive = config.non_interactive;
    let output_format = config.output_format;

    let mut child_cmd = Command::new(&config.acp_command.binary);
    let cmdtrace_env = CmdtraceEnv::detect();
    if cmdtrace_env.is_some() {
        tracing::debug!("command-trace passthrough detected; wrapping ACP child");
    }
    child_cmd
        .args(&config.acp_command.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);

    // Set HOME for the actual ACP agent if a session-specific home was provided.
    //
    // HOME Modification Policy (see specs/Public/Credentials-Management.md):
    // - `ah tui acp-client` (this process) keeps its own HOME unchanged
    // - Only the actual ACP agent binary (claude-code-acp, codex-acp, etc.) runs
    //   with the session-specific HOME to enable credential isolation
    //
    // This is important for proper config discovery:
    // - acp-client needs user's HOME to find its config at ~/.config/agent-harbor/
    // - The ACP agent needs session HOME to use session-specific credentials
    if let Some(session_home) = &config.session_home {
        tracing::debug!(
            session_home = %session_home.display(),
            "Setting HOME for ACP agent (session-specific credentials)"
        );
        child_cmd.env("HOME", session_home);

        // Log credential file status for debugging authentication issues
        let cred_path = session_home.join(".claude").join(".credentials.json");
        if cred_path.exists() {
            tracing::debug!(
                credentials_path = %cred_path.display(),
                "Claude credentials file exists in session home"
            );
        } else {
            tracing::warn!(
                credentials_path = %cred_path.display(),
                "Claude credentials file NOT found in session home - authentication may fail"
            );
        }
    } else {
        // No session_home means we're running directly (not via `ah agent start`)
        // The ACP agent will inherit the current HOME and find user's real credentials
        tracing::debug!(
            current_home = %std::env::var("HOME").unwrap_or_else(|_| "<not set>".to_string()),
            "No session_home provided - ACP agent will use inherited HOME"
        );
    }

    // Always capture stderr from the ACP agent binary to prevent log messages from
    // polluting the output:
    // - For TUI modes: stderr output before TUI initialization would corrupt the display
    // - For JSON modes: stderr would pollute the JSON output stream
    // The captured stderr is logged via tracing instead of being printed directly.
    child_cmd.stderr(std::process::Stdio::piped());

    // Hybrid client/server tracing: propagate recorder sockets (and passthrough hint)
    // so the upstream ACP agent shares the same shim/recorder as downstream clients.
    if let Some(trace) = &cmdtrace_env {
        trace.apply_to(&mut child_cmd);
    }

    let mut child = child_cmd.spawn().with_context(|| {
        format!(
            "failed to spawn ACP binary {}",
            config.acp_command.binary.display()
        )
    })?;
    debug_note!(
        "spawned ACP child command: {} {:?}",
        config.acp_command.binary.display(),
        config.acp_command.args
    );

    let stdin = child.stdin.take().context("failed to take ACP child stdin")?.compat_write();
    let stdout = child.stdout.take().context("failed to take ACP child stdout")?.compat();

    // Consume stderr asynchronously and log it via tracing instead of letting it
    // pollute the terminal output (either TUI or JSON stream).
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(acp_stderr = %line, "ACP agent stderr");
            }
        });
    }

    // Determine if we should run the TUI viewer based on output format:
    // - Text format with terminal → Show TUI
    // - Json/StreamJson/BasicText → No TUI, output only
    // - Non-terminal or recorder environment → No TUI
    let uses_tui_format = matches!(output_format, ah_domain_types::OutputFormat::Text);
    let run_viewer = uses_tui_format
        && std::io::stdout().is_terminal()
        && std::env::var("AH_TASK_MANAGER_SOCKET").is_err()
        && std::env::var("AH_RECORDER_IPC_SOCKET").is_err();

    let start = Instant::now();
    let client = UiClient {
        start,
        tx: activity_tx.clone(),
        terminals: Rc::new(RefCell::new(HashMap::new())),
        task_events: Rc::new(RefCell::new(None)),
        cmdtrace: cmdtrace_env.clone(),
        tool_completed: Rc::new(RefCell::new(false)),
        pending_thought: Rc::new(RefCell::new(String::new())),
        // In TUI mode, accumulate thoughts for single-row display.
        // In other modes (JSON, BasicText), emit immediately for streaming.
        accumulate_thoughts: run_viewer,
    };
    let client_for_events = client.clone();
    let client_for_conn = client;
    client_for_events.attach_task_event_sender(task_event_tx);

    tracing::debug!(
        output_format = ?output_format,
        is_non_interactive,
        run_viewer,
        has_prompt = config.prompt.is_some(),
        prompt_preview = ?config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>()),
        "ACP client mode selection"
    );

    // In non-interactive TUI mode, we hide the task entry and exit after first turn.
    // We achieve this by not providing the prompt_tx channel to the viewer.
    let show_task_entry = !is_non_interactive;

    // Create shutdown channel for TUI to signal when it exits.
    // The receiver is used by the main async loop to detect when to stop.
    let (shutdown_tx, shutdown_rx) = crossbeam_channel::bounded::<()>(1);

    // Build TUI parameters if we're running the viewer.
    // We use AgentActivityParams instead of AgentSessionDependencies because it's Send
    // and can be passed to a separate thread.
    let tui_params = if run_viewer {
        Some(AgentActivityParams {
            viewer_config: ViewerConfig {
                terminal_cols: 120,
                terminal_rows: 40,
                scrollback: 1_000_000,
                gutter: GutterConfig::default(),
                is_replay_mode: true,
            },
            task_manager: NullTaskManager::new(),
            activity_entries: Vec::new(),
            terminal_config: TerminalConfig::default(),
            settings: Settings::default(),
            autocomplete: None,
            theme: Theme::default(),
            live_activity_rx: Some(activity_rx),
            // Only provide prompt_tx if we want to show the task entry
            prompt_tx: if show_task_entry {
                Some(prompt_tx)
            } else {
                None
            },
            show_task_entry,
            shutdown_tx: Some(shutdown_tx),
        })
    } else {
        None
    };

    // Set TUI_ACTIVE flag before spawning viewer to suppress stdout writes
    if run_viewer {
        TUI_ACTIVE.store(true, Ordering::Relaxed);
    }

    // Spawn the TUI on a separate thread so its blocking event loop doesn't
    // starve the LocalSet that runs the ACP client async tasks.
    let tui_thread_handle = if let Some(params) = tui_params {
        tracing::debug!("Spawning TUI session viewer on separate thread");
        Some(std::thread::spawn(move || {
            let result = run_agent_activity_on_thread(params);
            if let Err(err) = result {
                tracing::warn!(error = %err, "Agent session viewer exited with error");
            }
            // Clear TUI_ACTIVE when viewer exits
            TUI_ACTIVE.store(false, Ordering::Relaxed);
        }))
    } else {
        None
    };

    let local = LocalSet::new();
    let run_future = local.run_until(async move {
        tracing::debug!(run_viewer, "Starting ACP client async context");

        tracing::debug!("Creating ACP ClientSideConnection");
        let (conn, io_fut) =
            acp::ClientSideConnection::new(client_for_conn, stdin, stdout, |fut| {
                tokio::task::spawn_local(fut);
            });
        tokio::task::spawn_local(io_fut);

        let conn = std::sync::Arc::new(conn);

        // Note: We do NOT subscribe to conn.subscribe() here because the UiClient handler
        // already receives session_notification calls via the SDK's MessageHandler trait.
        // Adding an explicit stream listener would cause duplicate notifications.

        let client_for_stream = client_for_events.clone();

        let init_request = acp::InitializeRequest {
            protocol_version: acp::V1,
            client_capabilities: acp::ClientCapabilities::default(),
            meta: None,
        };
        log_raw!("send", &init_request);
        tracing::debug!(
            protocol_version = %acp::V1,
            "ACP: Sending initialize request"
        );
        let init_response = conn.initialize(init_request).await?;
        tracing::debug!(
            agent_capabilities_load_session = init_response.agent_capabilities.load_session,
            "ACP: initialize completed - agent capabilities received"
        );
        debug_note!("initialize completed");

        let cwd = std::env::current_dir()?;
        let new_session_request = acp::NewSessionRequest {
            mcp_servers: Vec::new(),
            cwd,
            meta: None,
        };
        log_raw!("send", &new_session_request);
        tracing::debug!(
            cwd = %new_session_request.cwd.display(),
            "ACP: Sending new_session request"
        );
        let session = conn.new_session(new_session_request).await?;
        tracing::debug!(
            session_id = %session.session_id.0,
            "ACP: new_session completed - session established"
        );
        debug_note!("new_session completed: {}", session.session_id.0);

        let socket_session_id =
            std::env::var("AH_SESSION_ID").unwrap_or_else(|_| session.session_id.0.to_string());

        // Optional: forward TaskEvents to the task-manager socket when recording.
        let socket_forwarder = if let Ok(socket_path) = std::env::var("AH_TASK_MANAGER_SOCKET") {
            spawn_task_event_forwarder(socket_path, socket_session_id.clone()).await
        } else {
            None
        };

        // Fan-out TaskEvents based on output format:
        // - Json/StreamJson: Write JSON to stdout
        // - BasicText: Stream text to stdout (thoughts inline, events on separate lines)
        // - Text (TUI): Events are handled by the TUI activity view
        // Also forward to task-manager socket when recording (`ah agent record`).
        let mut completion_tx = Some(completion_tx);
        tokio::task::spawn_local(async move {
            // Writer for basic-text mode that handles streaming output
            let mut basic_text_writer = BasicTextWriter::new();

            while let Some(event) = task_event_rx.recv().await {
                if let Some(tx) = socket_forwarder.as_ref() {
                    let _ = tx.send(event.clone());
                }

                // Emit events based on output format
                match output_format {
                    ah_domain_types::OutputFormat::Json
                    | ah_domain_types::OutputFormat::StreamJson => {
                        // JSON output: serialize and write to stdout
                        if let Ok(line) = serde_json::to_string(&event) {
                            write_line_stdout(&line);
                        }
                    }
                    ah_domain_types::OutputFormat::BasicText => {
                        // Basic text: stream thoughts inline, write events on lines
                        match &event {
                            TaskEvent::Thought { thought, .. } => {
                                basic_text_writer.write_thought(thought);
                            }
                            _ => {
                                if let Some(line) = format_task_event_as_text(&event) {
                                    basic_text_writer.write_event(&line);
                                }
                            }
                        }
                    }
                    ah_domain_types::OutputFormat::Text => {
                        // TUI mode: events are handled by the TUI activity view,
                        // but we still emit JSON for recording purposes when not in TUI
                        if !TUI_ACTIVE.load(Ordering::Relaxed) {
                            if let Ok(line) = serde_json::to_string(&event) {
                                write_line_stdout(&line);
                            }
                        }
                    }
                }

                if matches!(event, TaskEvent::ToolResult { .. }) {
                    if let Some(tx) = completion_tx.take() {
                        let _ = tx.send(());
                    }
                }
            }

            // Flush at end of stream
            if matches!(output_format, ah_domain_types::OutputFormat::BasicText) {
                basic_text_writer.flush();
            }

            if let Some(tx) = completion_tx.take() {
                let _ = tx.send(());
            }
        });

        // In non-interactive mode, send the initial prompt and wait for the turn to complete.
        // The turn is complete when we receive the PromptResponse with a stopReason.
        if is_non_interactive {
            if let Some(prompt) = &config.prompt {
                let prompt_request = acp::PromptRequest {
                    session_id: session.session_id.clone(),
                    prompt: vec![prompt.clone().into()],
                    meta: None,
                };
                log_raw!("send", &prompt_request);
                tracing::debug!(
                    prompt_len = prompt.len(),
                    prompt_preview = %prompt.chars().take(50).collect::<String>(),
                    "Sending initial prompt to ACP agent (non-interactive mode)"
                );
                match conn.prompt(prompt_request).await {
                    Ok(response) => {
                        tracing::debug!(
                            stop_reason = ?response.stop_reason,
                            "ACP prompt completed with stopReason"
                        );
                        // Flush any accumulated thoughts now that the turn is complete.
                        // This ensures agent responses without tool calls are displayed.
                        client_for_events.flush_pending_thought();
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "ACP prompt failed");
                    }
                }
                debug_note!("prompt sent and turn completed");

                // Wait for the task event loop to finish processing all events.
                // The completion signal is sent when the channel closes or a ToolResult
                // is received. We use a timeout to prevent indefinite hanging.
                let completion_timeout = Duration::from_secs(5);
                let _ = timeout(completion_timeout, async {
                    let _ = completion_rx.await;
                })
                .await;
                debug_note!("non-interactive completion wait finished");
            }
        } else {
            // Interactive mode: set up prompt forwarding first, then send initial prompt.
            tracing::debug!(
                has_prompt = config.prompt.is_some(),
                run_viewer,
                "Interactive mode: setting up prompt forwarding"
            );

            // Forward prompts coming from the TUI task entry to ACP.
            // This must be set up BEFORE sending the initial prompt so that any user
            // prompts typed while the initial prompt is being processed are handled.
            let conn_clone = std::sync::Arc::clone(&conn);
            let session_id_for_ui = session.session_id.clone();
            tracing::debug!("spawn_local: starting TUI prompt forwarder");
            let client_for_prompt_flush = client_for_events.clone();
            tokio::task::spawn_local(async move {
                tracing::debug!(
                    "spawn_local: TUI prompt forwarder task started, waiting for prompts"
                );
                while let Some(text) = prompt_rx.recv().await {
                    let prompt_request = acp::PromptRequest {
                        session_id: session_id_for_ui.clone(),
                        prompt: vec![text.clone().into()],
                        meta: None,
                    };
                    log_raw!("send", &prompt_request);
                    tracing::debug!(
                        prompt_len = text.len(),
                        prompt_preview = %text.chars().take(50).collect::<String>(),
                        "spawn_local: forwarding TUI prompt to ACP"
                    );
                    match conn_clone.prompt(prompt_request).await {
                        Ok(response) => {
                            tracing::debug!(
                                stop_reason = ?response.stop_reason,
                                "spawn_local: TUI prompt completed"
                            );
                            // Flush any accumulated thoughts now that the turn is complete.
                            // This ensures agent responses without tool calls are displayed.
                            client_for_prompt_flush.flush_pending_thought();
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "spawn_local: TUI prompt failed");
                        }
                    }
                }
                tracing::debug!("spawn_local: TUI prompt forwarder exiting (channel closed)");
            });

            // Interactive prompt input (stdin lines) forwarded to ACP.
            // Only spawn stdin reader when NOT running TUI - in TUI mode, crossterm
            // captures keyboard input and prompts come via the prompt_tx channel.
            if !run_viewer {
                let (stdin_tx, mut stdin_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    let stdin = std::io::stdin();
                    let reader = stdin.lock();
                    for line in reader.lines() {
                        match line {
                            Ok(text) => {
                                if stdin_tx.send(text).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });

                // Forward stdin lines to ACP via tokio task
                let conn_clone = std::sync::Arc::clone(&conn);
                let session_id = session.session_id.clone();
                tokio::task::spawn_local(async move {
                    while let Some(line) = stdin_rx.recv().await {
                        let prompt_request = acp::PromptRequest {
                            session_id: session_id.clone(),
                            prompt: vec![line.into()],
                            meta: None,
                        };
                        log_raw!("send", &prompt_request);
                        let _ = conn_clone.prompt(prompt_request).await;
                    }
                });
            }

            // Send initial prompt if provided. This is done AFTER setting up the
            // prompt forwarders so that any user input during the initial turn is handled.
            if let Some(prompt) = &config.prompt {
                let prompt_request = acp::PromptRequest {
                    session_id: session.session_id.clone(),
                    prompt: vec![prompt.clone().into()],
                    meta: None,
                };
                log_raw!("send", &prompt_request);
                tracing::debug!(
                    prompt_len = prompt.len(),
                    prompt_preview = %prompt.chars().take(50).collect::<String>(),
                    "Sending initial prompt to ACP agent (interactive mode)"
                );
                // Send initial prompt directly (not via spawn_local) to ensure it's sent
                // and the agent starts processing. The TUI is already running on its
                // separate thread and will display agent activity as it streams in.
                match conn.prompt(prompt_request).await {
                    Ok(response) => {
                        tracing::debug!(
                            stop_reason = ?response.stop_reason,
                            "Initial prompt completed"
                        );
                        // Flush any accumulated thoughts now that the turn is complete.
                        // This ensures agent responses without tool calls are displayed.
                        client_for_events.flush_pending_thought();
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Initial prompt failed");
                    }
                }
            }

            // In interactive mode with TUI, we want to wait for the TUI to exit (via user quit).
            // The TUI viewer loop runs until the user presses 'q' or the activity channel closes.
            // We don't impose a timeout here - the user controls when to exit.
            if run_viewer {
                // Wait indefinitely - the TUI viewer controls the lifecycle.
                // The run_future will be cancelled by the outer 15s timeout only as a last resort.
                // In practice, dropping activity_tx when the TUI exits will end the session.
                tracing::debug!("Waiting for TUI completion signal (run_viewer=true)");
                let _ = completion_rx.await;
                debug_note!("TUI completion signal received");
                tracing::debug!("TUI completion signal received");
            } else {
                // Non-TUI interactive mode (e.g., piped output): wait briefly for completion.
                let completion_timeout = Duration::from_secs(6);
                let _ = timeout(completion_timeout, async {
                    let _ = completion_rx.await;
                })
                .await;
                debug_note!("completion wait finished");
            }
        }

        // Request session cancellation when:
        // - Non-interactive mode: always cancel after first turn (agent should exit)
        // - Interactive mode: only if we've seen a completed tool call
        let should_cancel = is_non_interactive || *client_for_stream.tool_completed.borrow();
        tracing::debug!(
            is_non_interactive,
            tool_completed = *client_for_stream.tool_completed.borrow(),
            should_cancel,
            "ACP: Checking if session cancellation needed"
        );
        if should_cancel {
            let cancel_notification = acp::CancelNotification {
                session_id: session.session_id.clone(),
                meta: None,
            };
            log_raw!("send", &cancel_notification);
            tracing::debug!(
                session_id = %session.session_id.0,
                "ACP: Sending cancel notification"
            );
            let _ = conn.cancel(cancel_notification).await;
            tracing::debug!("ACP: cancel notification sent");
        }

        // Give any spawned terminals a short grace period to report exits so
        // their final output makes it into the recording before we force-kill
        // the ACP child.
        let terminals_ref = client_for_stream.terminals.clone();
        let mut waited_ms = 0u64;
        while waited_ms < 2000 {
            let all_done = {
                let map = terminals_ref.borrow();
                map.values().all(|t| t.exit_status.is_some())
            };
            if all_done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            waited_ms += 50;
        }

        // Wait for the child to exit.
        let wait_res = timeout(Duration::from_secs(5), child.wait()).await;
        match wait_res {
            Ok(status) => {
                let _ = status?;
                debug_note!("child exited cleanly");
            }
            Err(_) => {
                tracing::warn!("ACP child did not exit within timeout; sending kill");
                let _ = child.start_kill();
                let _ = child.wait().await;
                debug_note!("child killed after timeout");
            }
        }
        // Drop sender to close the activity stream.
        drop(activity_tx);
        Ok::<(), anyhow::Error>(())
    });

    // In TUI mode, we race the ACP client against the TUI shutdown signal.
    // In non-TUI modes, we use a timeout to prevent hanging.
    if run_viewer {
        // TUI mode: race against shutdown signal from TUI.
        // Use a small polling interval to check the crossbeam channel.
        let shutdown_check = async {
            loop {
                // Check if TUI sent shutdown signal
                if shutdown_rx.try_recv().is_ok() {
                    tracing::debug!("TUI shutdown signal received");
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };

        tokio::select! {
            result = run_future => {
                if let Err(err) = result {
                    tracing::warn!(error = %err, "ACP client error");
                }
            }
            _ = shutdown_check => {
                tracing::debug!("TUI exited, shutting down ACP client");
            }
        }
    } else {
        // Non-TUI mode: use a timeout to prevent indefinite hanging
        match timeout(Duration::from_secs(15), run_future).await {
            Ok(res) => {
                if let Err(err) = res {
                    tracing::warn!(error = %err, "ACP client error");
                }
            }
            Err(_) => {
                tracing::warn!("acp client timed out; shutting down");
            }
        }
    }

    // Wait for the TUI thread to finish if it was spawned.
    // The TUI thread handles its own cleanup, but we wait here to ensure
    // proper shutdown ordering.
    if let Some(handle) = tui_thread_handle {
        let _ = handle.join();
    }

    // Ensure terminal cleanup runs when TUI was active.
    // The TUI session viewer normally calls cleanup_terminal() when its loop exits,
    // but we call cleanup here as a safety net in case the TUI thread was interrupted.
    // The cleanup function is idempotent - it checks CLEANUP_DONE and returns early
    // if already cleaned up.
    if run_viewer {
        TUI_ACTIVE.store(false, Ordering::Relaxed);
        crate::terminal::cleanup_terminal();
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::Client;
    use std::sync::Mutex;
    use std::{cell::RefCell, rc::Rc};

    use tempfile::NamedTempFile;
    use tokio::io::AsyncReadExt;
    static ENV_MUTEX: Mutex<()> = Mutex::new(());

    struct EnvRestore(Vec<(String, Option<String>)>);

    impl EnvRestore {
        fn capture(keys: &[&str]) -> Self {
            let captured = keys.iter().map(|k| ((*k).to_string(), std::env::var(k).ok())).collect();
            Self(captured)
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, val) in self.0.drain(..) {
                match val {
                    Some(v) => std::env::set_var(&key, v),
                    None => std::env::remove_var(&key),
                }
            }
        }
    }

    fn sample_request() -> acp::CreateTerminalRequest {
        acp::CreateTerminalRequest {
            session_id: acp::SessionId("sess-1".into()),
            command: "python".into(),
            args: vec!["script.py".into(), "--flag".into()],
            cwd: Some(std::path::PathBuf::from("/tmp/work")),
            env: vec![acp::EnvVariable {
                name: "KEY".into(),
                value: "VAL".into(),
                meta: None,
            }],
            output_byte_limit: None,
            meta: None,
        }
    }

    #[test]
    fn passthrough_wrapper_builds_when_session_socket_set() {
        let _lock = ENV_MUTEX.lock().unwrap();
        let _guard = EnvRestore::capture(&["AH_CMDTRACE_SESSION_SOCKET", "AH_CMDTRACE_AH_PATH"]);
        let tmp = tempfile::tempdir().expect("tmpdir");
        let sock_path = tmp.path().join("session.sock");
        std::fs::write(&sock_path, b"").expect("touch socket placeholder");
        std::env::set_var("AH_CMDTRACE_SESSION_SOCKET", &sock_path);
        std::env::set_var("AH_CMDTRACE_AH_PATH", "fake-ah");

        let cmd = build_passthrough_wrapped_command(&sample_request(), None).expect("wrapped");
        let std_cmd = cmd.as_std();

        assert_eq!(std_cmd.get_program().to_string_lossy(), "fake-ah");

        let args: Vec<String> =
            std_cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();

        // Leading scaffold should match `ah agent record --passthrough --cmd <rendered> --session-socket ...`
        assert_eq!(args[0..3], ["agent", "record", "--passthrough"]);
        let sock_str = sock_path.to_string_lossy().to_string();
        assert!(
            args.windows(2).any(|win| win[0] == "--session-socket" && win[1] == sock_str),
            "expected --session-socket {} in args: {:?}",
            sock_str,
            args
        );

        let envs: Vec<(String, Option<String>)> = std_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_string(),
                    v.map(|v| v.to_string_lossy().to_string()),
                )
            })
            .collect();
        assert!(
            envs.iter()
                .any(|(k, v)| k == "AH_CMDTRACE_SKIP_REWRITE" && v.as_deref() == Some("1"))
        );
    }

    #[test]
    fn passthrough_wrapper_skips_without_session_socket() {
        let _lock = ENV_MUTEX.lock().unwrap();
        let _guard = EnvRestore::capture(&["AH_CMDTRACE_SESSION_SOCKET"]);
        std::env::remove_var("AH_CMDTRACE_SESSION_SOCKET");

        assert!(build_passthrough_wrapped_command(&sample_request(), None).is_none());
    }

    #[test]
    fn cmdtrace_env_applies_passthrough_flag() {
        let trace = CmdtraceEnv {
            session_socket: "/tmp/session.sock".into(),
            parent_socket: Some("/tmp/parent.sock".into()),
            ah_path: "/usr/bin/ah".into(),
        };

        let mut cmd = Command::new("echo");
        trace.apply_to(&mut cmd);

        let envs: HashMap<String, Option<String>> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_string(),
                    v.map(|v| v.to_string_lossy().to_string()),
                )
            })
            .collect();

        assert_eq!(
            envs.get("AH_CMDTRACE_SESSION_SOCKET"),
            Some(&Some("/tmp/session.sock".into()))
        );
        assert_eq!(
            envs.get("AH_CMDTRACE_PARENT_SOCKET"),
            Some(&Some("/tmp/parent.sock".into()))
        );
        assert_eq!(
            envs.get("AH_CMDTRACE_AH_PATH"),
            Some(&Some("/usr/bin/ah".into()))
        );
        assert_eq!(envs.get("AH_CMDTRACE_PASSTHROUGH"), Some(&Some("1".into())));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tool_updates_emit_edits_and_status() {
        let (_tx, rx) = crossbeam_channel::unbounded();
        let client = UiClient {
            start: Instant::now(),
            tx: _tx,
            terminals: Rc::new(RefCell::new(HashMap::new())),
            task_events: Rc::new(RefCell::new(None)),
            cmdtrace: None,
            tool_completed: Rc::new(RefCell::new(false)),
            pending_thought: Rc::new(RefCell::new(String::new())),
            accumulate_thoughts: true,
        };

        let diff = acp::Diff {
            path: PathBuf::from("src/lib.rs"),
            old_text: Some("fn a() {}\n".into()),
            new_text: "fn a() {}\nfn b() {}\n".into(),
            meta: None,
        };

        let note = acp::SessionNotification {
            session_id: acp::SessionId("s".into()),
            update: acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate {
                id: acp::ToolCallId("tool-1".into()),
                fields: acp::ToolCallUpdateFields {
                    title: Some("edit".into()),
                    status: Some(acp::ToolCallStatus::Completed),
                    content: Some(vec![acp::ToolCallContent::Diff { diff: diff.clone() }]),
                    ..Default::default()
                },
                meta: None,
            }),
            meta: None,
        };

        client.session_notification(note).await.unwrap();

        let mut rows = Vec::new();
        while let Ok(row) = rx.try_recv() {
            rows.push(row);
        }

        let log = NamedTempFile::new().expect("temp log");
        std::fs::write(log.path(), format!("{rows:#?}")).expect("write log");

        assert!(
            rows.iter().any(|row| matches!(
                row,
                AgentActivityRow::AgentEdit {
                    file_path,
                    ..
                } if file_path.ends_with("src/lib.rs")
            )),
            "expected AgentEdit row"
        );

        assert!(
            rows.iter().any(|row| matches!(
                row,
                AgentActivityRow::ToolUse {
                    tool_execution_id,
                    status: ToolStatus::Completed,
                    ..
                } if tool_execution_id == "tool-1"
            )),
            "expected ToolUse completion"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn plan_updates_render_human_readable() {
        let (_tx, rx) = crossbeam_channel::unbounded();
        let client = UiClient {
            start: Instant::now(),
            tx: _tx,
            terminals: Rc::new(RefCell::new(HashMap::new())),
            task_events: Rc::new(RefCell::new(None)),
            cmdtrace: None,
            tool_completed: Rc::new(RefCell::new(false)),
            pending_thought: Rc::new(RefCell::new(String::new())),
            accumulate_thoughts: true,
        };

        let plan = acp::Plan {
            entries: vec![
                acp::PlanEntry {
                    content: "Analyze codebase".into(),
                    priority: acp::PlanEntryPriority::High,
                    status: acp::PlanEntryStatus::Pending,
                    meta: None,
                },
                acp::PlanEntry {
                    content: "Write patch".into(),
                    priority: acp::PlanEntryPriority::Medium,
                    status: acp::PlanEntryStatus::InProgress,
                    meta: None,
                },
            ],
            meta: None,
        };

        let note = acp::SessionNotification {
            session_id: acp::SessionId("s".into()),
            update: acp::SessionUpdate::Plan(plan),
            meta: None,
        };

        client.session_notification(note).await.unwrap();
        let mut rows = Vec::new();
        while let Ok(row) = rx.try_recv() {
            rows.push(row);
        }

        let log = NamedTempFile::new().expect("temp log");
        std::fs::write(log.path(), format!("{rows:#?}")).expect("write log");

        let thought = rows.iter().find_map(|row| match row {
            AgentActivityRow::AgentThought { thought } => Some(thought.clone()),
            _ => None,
        });
        assert!(
            thought
                .as_deref()
                .map(|t| t.contains("Plan (2 steps)") && t.contains("Analyze"))
                .unwrap_or(false),
            "plan text should be human readable"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn forwards_task_events_over_socket() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let sock_path = dir.path().join("tm.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).expect("bind");

        let sender =
            spawn_task_event_forwarder(sock_path.to_string_lossy().to_string(), "sess-42".into())
                .await
                .expect("sender");

        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).await.expect("len");
        let len = u32::from_le_bytes(len_buf) as usize;
        let mut id_buf = vec![0u8; len];
        stream.read_exact(&mut id_buf).await.expect("id");
        assert_eq!(String::from_utf8(id_buf).unwrap(), "sess-42");

        sender
            .send(TaskEvent::Thought {
                thought: "hello".into(),
                reasoning: None,
                ts: Utc::now(),
            })
            .expect("send");

        let msg = TaskManagerMessage::read_from(&mut stream).await.expect("message");
        match msg {
            TaskManagerMessage::SessionEvent(SessionEvent::Thought(ev)) => {
                assert_eq!(String::from_utf8(ev.thought).unwrap(), "hello");
            }
            other => panic!("unexpected message {other:?}"),
        }
    }

    #[test]
    fn cmdtrace_detect_requires_existing_socket() {
        let _lock = ENV_MUTEX.lock().unwrap();
        let _guard = EnvRestore::capture(&["AH_CMDTRACE_SESSION_SOCKET"]);
        std::env::set_var("AH_CMDTRACE_SESSION_SOCKET", "/tmp/missing.sock");
        assert!(
            CmdtraceEnv::detect().is_none(),
            "detect should fail when socket path is missing"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn permission_requests_auto_allow() {
        let (_tx, _rx) = crossbeam_channel::unbounded();
        let client = UiClient {
            start: Instant::now(),
            tx: _tx,
            terminals: Rc::new(RefCell::new(HashMap::new())),
            task_events: Rc::new(RefCell::new(None)),
            cmdtrace: None,
            tool_completed: Rc::new(RefCell::new(false)),
            pending_thought: Rc::new(RefCell::new(String::new())),
            accumulate_thoughts: true,
        };
        let resp = client
            .request_permission(acp::RequestPermissionRequest {
                session_id: acp::SessionId("s".into()),
                tool_call: acp::ToolCallUpdate {
                    id: acp::ToolCallId("tool-1".into()),
                    fields: Default::default(),
                    meta: None,
                },
                options: vec![],
                meta: None,
            })
            .await
            .expect("permission ok");
        match resp.outcome {
            acp::RequestPermissionOutcome::Selected { option_id } => {
                assert_eq!(option_id.0, "allow".into());
            }
            other => panic!("unexpected outcome {other:?}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn read_write_roundtrip() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let file = dir.path().join("foo.txt");
        tokio::fs::write(&file, "hello").await.unwrap();

        let (_tx, _rx) = crossbeam_channel::unbounded();
        let client = UiClient {
            start: Instant::now(),
            tx: _tx,
            terminals: Rc::new(RefCell::new(HashMap::new())),
            task_events: Rc::new(RefCell::new(None)),
            cmdtrace: None,
            tool_completed: Rc::new(RefCell::new(false)),
            pending_thought: Rc::new(RefCell::new(String::new())),
            accumulate_thoughts: true,
        };

        let read = client
            .read_text_file(acp::ReadTextFileRequest {
                session_id: acp::SessionId("s".into()),
                path: file.clone(),
                line: None,
                limit: None,
                meta: None,
            })
            .await
            .expect("read ok");
        assert_eq!(read.content, "hello");

        client
            .write_text_file(acp::WriteTextFileRequest {
                session_id: acp::SessionId("s".into()),
                path: file.clone(),
                content: "world".into(),
                meta: None,
            })
            .await
            .expect("write ok");

        let read2 = client
            .read_text_file(acp::ReadTextFileRequest {
                session_id: acp::SessionId("s".into()),
                path: file,
                line: None,
                limit: None,
                meta: None,
            })
            .await
            .expect("read2 ok");
        assert_eq!(read2.content, "world");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn terminal_output_is_exposed() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_tx, _rx) = crossbeam_channel::unbounded();
                let client = UiClient {
                    start: Instant::now(),
                    tx: _tx,
                    terminals: Rc::new(RefCell::new(HashMap::new())),
                    task_events: Rc::new(RefCell::new(None)),
                    cmdtrace: None,
                    tool_completed: Rc::new(RefCell::new(false)),
                    pending_thought: Rc::new(RefCell::new(String::new())),
                    accumulate_thoughts: true,
                };

                // Skip gracefully if we cannot spawn a shell in this environment.
                if tokio::process::Command::new("sh")
                    .arg("-c")
                    .arg("echo smoke")
                    .output()
                    .await
                    .is_err()
                {
                    return;
                }

                let req = acp::CreateTerminalRequest {
                    session_id: acp::SessionId("s".into()),
                    command: "sh".into(),
                    args: vec!["-c".into(), "printf 'acp-terminal\\n'".into()],
                    cwd: None,
                    env: vec![],
                    output_byte_limit: None,
                    meta: None,
                };

                let resp = client.create_terminal(req).await.expect("terminal create");
                let term_id = resp.terminal_id;

                let _ = client
                    .wait_for_terminal_exit(acp::WaitForTerminalExitRequest {
                        session_id: acp::SessionId("s".into()),
                        terminal_id: term_id.clone(),
                        meta: None,
                    })
                    .await
                    .expect("wait exit");

                tokio::task::yield_now().await;

                let output = client
                    .terminal_output(acp::TerminalOutputRequest {
                        session_id: acp::SessionId("s".into()),
                        terminal_id: term_id,
                        meta: None,
                    })
                    .await
                    .expect("terminal output");

                let log = NamedTempFile::new().expect("temp log");
                std::fs::write(log.path(), &output.output).expect("write log");
                assert!(
                    output.output.contains("acp-terminal"),
                    "terminal output should propagate"
                );
            })
            .await;
    }
}
