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
//! See specs/ACP-Gaps.status.org M5 for the rationale behind keeping
//! this architecture while using shared translation utilities from ah-acp-bridge.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{sync::Arc, time::Instant};

use ah_agents::command_trace_bridge::{
    CommandTraceBridge, CommandTraceBridgeConfig, shim_environment_vars,
};
use anyhow::Context;
use tempfile::TempDir;

use crate::view_model::task_execution::AgentActivityRow;
use crate::{
    agent_session_loop::{AgentActivityParams, run_agent_activity_on_thread},
    settings::Settings,
    terminal::TerminalConfig,
    theme::Theme,
    viewer::ViewerConfig,
};
use ah_core::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS;
use ah_core::task_manager::{
    SaveDraftResult, SessionEvent as CoreSessionEvent, TaskLaunchParams, TaskLaunchResult,
    TaskManager, TaskStopResult,
};
use ah_core::task_manager_wire::AcpClientDaemon;
use ah_domain_types::task::{TaskInfo, ToolStatus};
use ah_domain_types::{AcpLaunchCommand, LogLevel, TaskExecution, TaskState};
use ah_rest_api_contract::types::{
    SessionEvent, SessionLogLevel, SessionStatus, SessionToolStatus,
};
#[cfg(unix)]
use libc;
use std::collections::HashMap;
use tokio::time::Duration;
use uuid::Uuid;

const ACP_PROMPT_DISPATCH_TIMEOUT: Duration = Duration::from_secs(5);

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
#[allow(dead_code)]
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
#[allow(unused_macros)]
macro_rules! log_raw {
    ($direction:expr, $message:expr) => {
        raw_log::write_raw($direction, $message)
    };
}

/// No-op when raw logging is disabled - compiles to nothing.
#[cfg(not(feature = "acp-raw-log"))]
#[allow(unused_macros)]
macro_rules! log_raw {
    ($direction:expr, $message:expr) => {};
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

/// Format a CoreSessionEvent as human-readable text for basic-text output mode.
///
/// This function formats non-thought CoreSessionEvents. Thought events should be handled
/// by the `BasicTextAccumulator` to properly buffer streaming chunks.
///
/// Returns the formatted line if there is output to emit, or None for events that
/// should be skipped (e.g., debug-level events, raw ACP messages).
fn format_task_event_as_text(event: &CoreSessionEvent) -> Option<String> {
    match event {
        CoreSessionEvent::Thought { .. } => {
            // Thoughts are handled by BasicTextAccumulator
            None
        }
        CoreSessionEvent::Status { status, .. } => Some(format!("[status] {}", status)),
        CoreSessionEvent::Log {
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
        CoreSessionEvent::ToolUse {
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
        CoreSessionEvent::ToolResult {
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
        CoreSessionEvent::FileEdit {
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
        CoreSessionEvent::FileRead { file_path, .. } => Some(format!("[read] {}", file_path)),
        CoreSessionEvent::UserInput {
            author, content, ..
        } => Some(format!("[{}] {}", author, content)),
        CoreSessionEvent::SandboxCommandStarted {
            command,
            cwd,
            execution_id,
            ..
        } => {
            let cwd_str =
                cwd.as_ref().map(|p| format!(" (in {})", p.display())).unwrap_or_default();
            Some(format!("[run] [{}] {}{}", execution_id, command, cwd_str))
        }
        CoreSessionEvent::SandboxCommandCompleted {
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
        CoreSessionEvent::RawAcpMessage { .. } => {
            // Raw ACP messages are typically only relevant for debugging/passthrough
            // Skip in basic-text mode
            None
        }
        CoreSessionEvent::SubAgent {
            sub_agent_id,
            event,
            ..
        } => Some(format!("[sub-agent {}] event: {:?}", sub_agent_id, event,)),
        CoreSessionEvent::Delegation {
            kind, description, ..
        } => Some(format!(
            "[delegation] {}: {}",
            kind,
            description.as_deref().unwrap_or("")
        )),
        CoreSessionEvent::Orchestration {
            kind, description, ..
        } => Some(format!(
            "[orchestration] {}: {}",
            kind,
            description.as_deref().unwrap_or("")
        )),
        CoreSessionEvent::ContextFiles {
            kind, total_count, ..
        } => Some(format!(
            "[context] {}: {} files in context",
            kind, total_count
        )),
        CoreSessionEvent::CommandStart {
            executable,
            args,
            pid,
            ..
        } => {
            let cmd = if args.is_empty() {
                executable.clone()
            } else {
                format!("{} {}", executable, args.join(" "))
            };
            Some(format!("[cmd:{}] {}", pid, cmd))
        }
        CoreSessionEvent::WorkspacePrepared { .. } => {
            // WorkspacePrepared is an internal event for TUI tracking, not shown to user
            None
        }
        CoreSessionEvent::CommandChunk {
            execution_id,
            data,
            is_stderr,
            ..
        } => {
            let output = String::from_utf8_lossy(data);
            let prefix = if *is_stderr { "err" } else { "out" };
            // Only show non-empty output
            if output.trim().is_empty() {
                None
            } else {
                Some(format!("[{}:{}] {}", prefix, execution_id, output.trim()))
            }
        }
        CoreSessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ..
        } => {
            let status = match (exit_code, signal) {
                (Some(0), _) => "ok".to_string(),
                (Some(code), _) => format!("exit {}", code),
                (None, Some(sig)) => format!("signal {}", sig),
                (None, None) => "unknown".to_string(),
            };
            Some(format!("[end:{}] {}", execution_id, status))
        }
        CoreSessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ..
        } => {
            let op = if *is_create { "created" } else { "modified" };
            Some(format!(
                "[write:{}] {} {} ({} bytes)",
                execution_id, op, file_path, bytes_written
            ))
        }
        CoreSessionEvent::AgentMessage {
            content,
            is_thinking,
            ..
        } => {
            // Format agent messages for basic-text mode
            // Thinking messages are prefixed differently from user-facing messages
            if *is_thinking {
                Some(format!("[thinking] {}", content))
            } else {
                Some(format!("[agent] {}", content))
            }
        }
        CoreSessionEvent::Plan {
            entries, is_update, ..
        } => {
            let entries_str = entries
                .iter()
                .map(|e| {
                    format!(
                        "  - [{}] {}",
                        format!("{:?}", e.status).to_lowercase(),
                        e.content
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Some(format!(
                "[plan{}] {} items:\n{}",
                if *is_update { " update" } else { "" },
                entries.len(),
                entries_str
            ))
        }
        CoreSessionEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ..
        } => Some(format!(
            "[turn_complete] {} ({}/{} tokens)",
            stop_reason, input_tokens, output_tokens
        )),
        CoreSessionEvent::LlmRequest {
            model,
            usage,
            is_session_tied,
            ..
        } => {
            let token_summary = usage
                .as_ref()
                .and_then(|usage| usage.input_tokens.zip(usage.output_tokens))
                .map(|(input_tokens, output_tokens)| {
                    format!("{input_tokens}/{output_tokens} tokens")
                })
                .unwrap_or_else(|| "tokens unavailable".to_string());
            Some(format!(
                "[llm_request] {} ({}, session_tied={})",
                model, token_summary, is_session_tied
            ))
        }
        CoreSessionEvent::AgentQuestion { kind, prompt, .. } => {
            Some(format!("[agent_question:{:?}] {}", kind, prompt))
        }
        CoreSessionEvent::SessionAccount { event, .. } => Some(format!(
            "[{}] {}",
            event.kind(),
            serde_json::to_string(event).unwrap_or_default()
        )),
        CoreSessionEvent::PriorityChanged { from, to, by, .. } => {
            Some(format!("[priority] {from} -> {to} (by {by})"))
        }
        // A usage record and the agent's session report are ledger data,
        // not output.
        CoreSessionEvent::LlmUsage { .. }
        | CoreSessionEvent::AgentSessionReport { .. }
        | CoreSessionEvent::CostLineage { .. }
        | CoreSessionEvent::PreventedHalts { .. } => None,
    }
}

/// Config passed from CLI/AgentLaunchConfig.
#[derive(Debug, Clone)]
pub struct AcpClientConfig {
    pub acp_command: AcpLaunchCommand,
    /// Optional model id to set for the session via ACP `session/set_model`.
    ///
    /// This is especially important for Codex ChatGPT-account sessions where
    /// effort-suffixed model ids (e.g. `gpt-5.2-codex/xhigh`) are rejected.
    pub model_id: Option<String>,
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
    /// This policy is documented in specs/Credentials-Management.md.
    pub session_home: Option<PathBuf>,
    /// Optional path to task manager socket for direct event forwarding.
    /// When specified, CoreSessionEvents will be forwarded to this socket for
    /// integration with LocalTaskManager or RestTaskManager.
    pub task_manager_socket: Option<PathBuf>,
    /// Hand the agent this process's stdin and stdout instead of driving
    /// it: the ACP stream then passes straight between this process's
    /// parent and the agent (`ah agent start --acp-stdio`, the Manager's
    /// long-lived ACP host). No prompt, viewer or command tracing.
    pub stdio_bridge: bool,
}

/// `--stdio-bridge`: run the agent with this process's stdin and stdout, so
/// this process's caller is its ACP client (`ah agent start --acp-stdio`).
/// The agent gets the session home as `HOME`, as a driven agent does; the
/// command-trace bridge and the viewer are for a driven session, so neither
/// runs. Fails when the agent exits unsuccessfully, so the launch reports it.
///
/// The agent's group gets a watchdog, as an access point's adapters do: the
/// caller may stop this process with `SIGKILL` (the Manager's host kills
/// the launch's process group), which runs no code here, and an agent that
/// does not act on the end of its input would then keep running with its
/// helpers. The watchdog is served by this executable, so this runs only
/// in one whose `main` serves it (`ah`, which calls
/// `ah_agents::agent_process_group::watchdog::main_if_requested`).
async fn run_stdio_bridge(config: &AcpClientConfig) -> anyhow::Result<()> {
    if config.task_manager_socket.is_some() {
        tracing::warn!(
            "--stdio-bridge does not forward session events to the task manager socket: \
             the caller records the session from the ACP stream"
        );
    }
    let env_vars = agent_env_vars_with_session_home(Vec::new(), config.session_home.as_deref());
    let mut init = ah_agents::agent_init::AgentInitConfig::new().env_vars(env_vars);
    init.working_dir = Some(std::env::current_dir().context("read the working directory")?);
    #[cfg(unix)]
    {
        init = init.group_watchdog(
            ah_proc_contain::command_supervisor::executable()
                .context("locate this executable to serve the agent's group watchdog")?,
        );
    }
    let status =
        ah_agents::agent_init::run_agent_with_inherited_stdio(&config.acp_command, &init).await?;
    if !status.success() {
        anyhow::bail!(
            "the ACP agent {} exited with {status}",
            config.acp_command.to_command_string()
        );
    }
    Ok(())
}

/// Derive a concise display name for the ACP agent bridged by `cmd`, for the
/// structured-only session-viewer footer's passive ` <Agent> (ACP) ` label.
///
/// `ah acp client` models every ACP agent generically as
/// [`AgentSoftware::Acp`](ah_domain_types::AgentSoftware::Acp); the only concrete
/// identity signal is the launch-command **binary**. We therefore take the binary
/// file stem (dropping directory + extension), normalize it (lowercase, strip `-`
/// and `_`), and map it through
/// [`AgentSoftware::from_str_flexible`](ah_domain_types::AgentSoftware::from_str_flexible)
/// — which already accepts the ACP binary stems (`codex-acp` → Codex,
/// `claude-code-acp` → Claude, `opencode-local` → Opencode, `goose`, `gemini`,
/// …). On a match we use the concise
/// [`short_display_name`](ah_domain_types::AgentSoftware::short_display_name)
/// (e.g. "Claude" rather than "Claude Code"); for an unknown binary (e.g.
/// `mock-agent`) we fall back to the raw file stem so the label is still
/// meaningful.
pub fn acp_agent_label_name(cmd: &AcpLaunchCommand) -> String {
    let stem = cmd
        .binary
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| cmd.binary.to_string_lossy().to_string());
    let normalized = stem.to_lowercase().replace(['-', '_'], "");
    match ah_domain_types::AgentSoftware::from_str_flexible(&normalized) {
        Some(agent) => agent.short_display_name().to_string(),
        None => stem,
    }
}

#[async_trait::async_trait]
trait AcpSession {
    async fn start(&mut self) -> anyhow::Result<()>;
    async fn set_model(&mut self, model_id: &str) -> anyhow::Result<()>;
    async fn send_prompt(&mut self, prompt: &str) -> anyhow::Result<()>;
}

#[async_trait::async_trait]
impl AcpSession for ah_agents::TuiAcpSession {
    async fn start(&mut self) -> anyhow::Result<()> {
        ah_agents::TuiAcpSession::start(self).await
    }

    async fn set_model(&mut self, model_id: &str) -> anyhow::Result<()> {
        ah_agents::TuiAcpSession::set_model(self, model_id).await
    }

    async fn send_prompt(&mut self, prompt: &str) -> anyhow::Result<()> {
        ah_agents::TuiAcpSession::send_prompt(self, prompt).await
    }
}

fn normalize_model_id(model_id: &str) -> &str {
    let trimmed = model_id.trim();
    let normalized = trimmed.strip_prefix("openai/").unwrap_or(trimmed);

    let Some((base, suffix)) = normalized.split_once('/') else {
        return normalized;
    };

    // Codex ACP (and some other OpenAI clients) expose reasoning-effort variants via a
    // slash suffix (e.g. `gpt-5.2-codex/xhigh`). Codex ChatGPT-account sessions reject
    // those ids, so normalize to the base model id.
    if base.starts_with("gpt-")
        && matches!(
            suffix,
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
        )
    {
        return base;
    }

    normalized
}

const ACP_AGENT_ENV_PASSTHROUGH_KEYS: &[&str] = &[
    "ACP_LLM_API",
    "ACP_LLM_API_KEY",
    "ACP_SNAPSHOT_CMD",
    "AH_CMDTRACE_AH_PATH",
    "AH_CMDTRACE_CONNECT_REDIRECT_DEBUG",
    "AH_CMDTRACE_CONNECT_REDIRECT_LOG",
    "AH_CMDTRACE_DISABLE_SHIM",
    "AH_CMDTRACE_PARENT_SOCKET",
    "AH_CMDTRACE_PASSTHROUGH",
    "AH_CMDTRACE_SESSION_SOCKET",
    "AH_REMOTE_COMMAND_EXEC_SOCKET",
    "GROK_HOME",
    "GROK_CLI_CHAT_PROXY_BASE_URL",
    "XAI_API_KEY",
];

// AH control-plane variables are capabilities of the recorder/daemon, not of
// the untrusted ACP agent process; `ACP_AGENT_FORBIDDEN_ENV_KEYS` (imported
// from `ah_core::agent_paths`) keeps this boundary defensive even when a caller
// accidentally includes one in explicit agent environment overrides. The single
// definition lives in `ah-core` because the same list is applied a second time
// at the actual vendor spawn (`ah_agents::agent_init::spawn_and_initialize`),
// which strips the INHERITED process environment that this override filter
// cannot reach.

fn process_agent_env_passthrough() -> Vec<(String, String)> {
    ACP_AGENT_ENV_PASSTHROUGH_KEYS
        .iter()
        .filter_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| ((*key).to_string(), value))
        })
        .collect()
}

fn push_or_replace_env(env_vars: &mut Vec<(String, String)>, key: &str, value: String) {
    let value = value.trim().to_string();
    if value.is_empty() {
        return;
    }

    env_vars.retain(|(existing, _)| existing != key);
    env_vars.push((key.to_string(), value));
}

fn agent_env_vars_with_session_home(
    env_vars: Vec<(String, String)>,
    session_home: Option<&Path>,
) -> Vec<(String, String)> {
    agent_env_vars_with_session_home_and_passthrough(
        env_vars,
        session_home,
        process_agent_env_passthrough(),
    )
}

fn agent_env_vars_with_session_home_and_passthrough(
    mut env_vars: Vec<(String, String)>,
    session_home: Option<&Path>,
    passthrough_env: Vec<(String, String)>,
) -> Vec<(String, String)> {
    env_vars.retain(|(key, _)| !ACP_AGENT_FORBIDDEN_ENV_KEYS.contains(&key.as_str()));

    for (key, value) in passthrough_env {
        if ACP_AGENT_FORBIDDEN_ENV_KEYS.contains(&key.as_str()) {
            continue;
        }
        push_or_replace_env(&mut env_vars, &key, value);
    }

    let Some(session_home) = session_home else {
        return env_vars;
    };

    let home_value = session_home.to_string_lossy().to_string();

    push_or_replace_env(&mut env_vars, "HOME", home_value.clone());

    #[cfg(windows)]
    {
        push_or_replace_env(&mut env_vars, "USERPROFILE", home_value);
    }

    env_vars
}

#[cfg(test)]
async fn start_session_and_send_initial_prompt(
    session: &mut impl AcpSession,
    config: &AcpClientConfig,
    is_non_interactive: bool,
) -> anyhow::Result<()> {
    start_session_and_configure_model(session, config).await?;
    send_initial_prompt(session, config, is_non_interactive).await
}

async fn start_session_and_configure_model(
    session: &mut impl AcpSession,
    config: &AcpClientConfig,
) -> anyhow::Result<()> {
    session.start().await?;

    // Only an explicit request selects a model; otherwise the bridge keeps the
    // agent's own default (specs/Model-Selection.md).
    let model = config
        .model_id
        .clone()
        .filter(|model| !model.trim().is_empty() && model != "default");
    if let Some(model_id) = model {
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            session.set_model(normalize_model_id(&model_id)),
        )
        .await
        .context("ACP model selection timed out")?;
        result.with_context(|| format!("ACP model selection failed for {model_id}"))?;
    }

    Ok(())
}

async fn send_initial_prompt(
    session: &mut impl AcpSession,
    config: &AcpClientConfig,
    is_non_interactive: bool,
) -> anyhow::Result<()> {
    if let Some(prompt) = &config.prompt {
        tracing::debug!(
            prompt_len = prompt.len(),
            prompt_preview = %prompt.chars().take(50).collect::<String>(),
            non_interactive = is_non_interactive,
            "Sending initial prompt to ACP agent"
        );
        session.send_prompt(prompt).await?;
    }

    Ok(())
}

/// Whether this launch is **one turn**: non-interactive *and* carrying its own
/// task.
///
/// `--non-interactive` alone does not make a launch one turn. A non-interactive
/// launch with **no** prompt is an empty start (`specs/CLI/direct-launchers.md`
/// § "Starting empty"): it "has run no turn, and waits for
/// `ah session prompt <id>`", and "the session it produces is a conversation, not
/// a single turn" (`ah-lib/skills/agentic-development/Sessions.md`).
/// Treating it as one turn withheld the reverse prompt channel from it and
/// discarded any socket prompt that did arrive, so the documented loop could
/// not deliver a single prompt
/// (issue `2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on`, fixed in `842444bfe7`).
///
/// What still follows the plain `--non-interactive` flag is everything about a
/// *person at a terminal*: whether the viewer shows a task entry and whether its
/// typed prompts are forwarded. An empty start has no such person.
fn bounded_to_one_turn(non_interactive: bool, has_initial_prompt: bool) -> bool {
    non_interactive && has_initial_prompt
}

fn new_tui_acp_session_id() -> String {
    Uuid::new_v4().to_string()
}

/// Decide whether this client has any source capable of supplying another turn.
///
/// A terminal viewer and the task-manager's structured prompt socket are the
/// two supported follow-up sources. Without either source, retaining the ACP
/// process after `end_turn` only leaves a headless recorder waiting forever.
/// The error a failed ACP run exits with: the one logged before the session
/// first reported `Failed`, not shutdown diagnostics logged after it.
#[derive(Debug, Default)]
struct CausalError {
    latest: Option<String>,
    cause: Option<String>,
}

impl CausalError {
    fn observe(&mut self, event: &CoreSessionEvent) {
        match event {
            CoreSessionEvent::Log {
                level: LogLevel::Error,
                message,
                ..
            } => self.latest = Some(message.clone()),
            CoreSessionEvent::Status {
                status: TaskState::Failed,
                ..
            } if self.cause.is_none() => self.cause = self.latest.clone(),
            _ => {}
        }
    }

    fn into_message(self) -> Option<String> {
        self.cause.or(self.latest)
    }
}

fn terminate_after_first_turn(
    one_turn: bool,
    run_viewer: bool,
    has_structured_prompt_source: bool,
) -> bool {
    one_turn || (!run_viewer && !has_structured_prompt_source)
}

/// Very small TaskManager stub to satisfy the Agent Activity loop.
pub(crate) struct NullTaskManager {
    tx: tokio::sync::broadcast::Sender<CoreSessionEvent>,
}

impl NullTaskManager {
    pub(crate) fn new() -> Arc<Self> {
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

    fn task_events_receiver(
        &self,
        _task_id: &str,
    ) -> tokio::sync::broadcast::Receiver<CoreSessionEvent> {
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

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Failure {
            error: "task stopping not supported in ACP client stub".into(),
        }
    }

    fn description(&self) -> &str {
        "null-task-manager"
    }
}

/// Translate CoreSessionEvent from TuiAcpSession into AgentActivityRow for TUI display.
///
/// This function bridges the gap between the session event system (CoreSessionEvent)
/// and the TUI rendering system (AgentActivityRow). Not all CoreSessionEvent variants
/// have corresponding AgentActivityRow variants - some are handled differently:
///
/// - Status/Log events: Not rendered as activity rows (handled separately)
/// - SandboxCommandStarted/Completed: Rendered as ToolUse rows
/// - RawAcpMessage: Skipped (internal protocol detail)
///
/// # Arguments
///
/// * `event` - The CoreSessionEvent to translate
/// * `tool_registry` - A mutable map tracking tool execution state for correlating
///   ToolUse and ToolResult events into a single AgentActivityRow
///
/// # Returns
///
/// An optional AgentActivityRow. Returns None for events that don't map to activity rows.
pub(crate) fn task_event_to_activity_row(
    event: &CoreSessionEvent,
    tool_registry: &mut HashMap<String, AgentActivityRow>,
) -> Option<AgentActivityRow> {
    match event {
        CoreSessionEvent::Thought { thought, .. } => Some(AgentActivityRow::AgentThought {
            thought: thought.clone(),
        }),

        CoreSessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ..
        } => Some(AgentActivityRow::AgentEdit {
            file_path: file_path.clone(),
            lines_added: *lines_added,
            lines_removed: *lines_removed,
            description: description.clone(),
        }),

        CoreSessionEvent::UserInput {
            author, content, ..
        } => Some(AgentActivityRow::UserInput {
            author: author.clone(),
            content: content.clone(),
            input_type: crate::view_model::task_execution::InputType::Text,
            confirmed: true,
            timestamp: Instant::now(),
        }),

        CoreSessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ..
        } => {
            // Create or update the tool use row, carrying the actual command
            // line for shell/bash-like tools so the RAN card renders the real
            // command (`$ echo …`) instead of just the tool name (`$ Bash`).
            let row = AgentActivityRow::ToolUse {
                tool_name: tool_name.clone(),
                command: crate::view_model::task_execution::command_from_tool_args(
                    tool_name, tool_args,
                ),
                tool_execution_id: tool_execution_id.clone(),
                last_line: None,
                completed: false,
                status: *status,
                pipeline: None,
                start_time: std::time::Instant::now(),
                end_time: None,
            };
            tool_registry.insert(tool_execution_id.clone(), row.clone());
            Some(row)
        }

        CoreSessionEvent::ToolResult {
            tool_name,
            tool_execution_id,
            tool_output,
            status,
            ..
        } => {
            // Update existing tool use row to mark it completed
            if let Some(existing) = tool_registry.get_mut(tool_execution_id) {
                if let AgentActivityRow::ToolUse {
                    last_line,
                    completed,
                    status: existing_status,
                    end_time,
                    ..
                } = existing
                {
                    *last_line = Some(tool_output.clone());
                    *completed = true;
                    *existing_status = *status;
                    *end_time = Some(std::time::Instant::now());
                    return Some(existing.clone());
                }
            }

            // Fallback: create a new row if we didn't see the ToolUse event
            let now = std::time::Instant::now();
            Some(AgentActivityRow::ToolUse {
                tool_name: tool_name.clone(),
                command: None,
                tool_execution_id: tool_execution_id.clone(),
                last_line: Some(tool_output.clone()),
                completed: true,
                status: *status,
                pipeline: None,
                start_time: now,
                end_time: Some(now),
            })
        }

        CoreSessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ..
        } => {
            // Render sandbox commands as ToolUse rows
            let row = AgentActivityRow::ToolUse {
                tool_name: "sandbox".to_string(),
                command: None,
                tool_execution_id: execution_id.clone(),
                last_line: Some(command.clone()),
                completed: false,
                status: ToolStatus::Started,
                pipeline: None,
                start_time: std::time::Instant::now(),
                end_time: None,
            };
            tool_registry.insert(execution_id.clone(), row.clone());
            Some(row)
        }

        CoreSessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            pipeline_status,
            ..
        } => {
            // Update existing sandbox command row to mark it completed
            if let Some(existing) = tool_registry.get_mut(execution_id) {
                if let AgentActivityRow::ToolUse {
                    completed,
                    status,
                    pipeline,
                    ..
                } = existing
                {
                    *completed = true;
                    *status = if exit_code == &Some(0) {
                        ToolStatus::Completed
                    } else {
                        ToolStatus::Failed
                    };

                    // Convert pipeline status if present
                    if let Some(pipeline_segs) = pipeline_status {
                        let segments = pipeline_segs
                            .iter()
                            .map(|seg| {
                                let status = if seg.exit_code == Some(0) {
                                    Some(crate::view_model::task_execution::PipelineStatus::Success)
                                } else if seg.exit_code.is_some() {
                                    Some(crate::view_model::task_execution::PipelineStatus::Failed)
                                } else {
                                    None
                                };
                                let output_size = if seg.output_bytes > 0 {
                                    Some(crate::l10n::tr(&ah_l10n::tn!(
                                        "{$count} bytes",
                                        "{$count} bytes",
                                        count = seg.output_bytes
                                    )))
                                } else {
                                    None
                                };
                                crate::view_model::task_execution::PipelineSegment::new(
                                    status,
                                    output_size,
                                )
                            })
                            .collect();
                        *pipeline =
                            Some(crate::view_model::task_execution::PipelineMeta { segments });
                    }

                    return Some(existing.clone());
                }
            }

            // Fallback: create a new row if we didn't see the SandboxCommandStarted event
            let status = if exit_code == &Some(0) {
                ToolStatus::Completed
            } else {
                ToolStatus::Failed
            };
            let now = std::time::Instant::now();
            Some(AgentActivityRow::ToolUse {
                tool_name: "sandbox".to_string(),
                command: None,
                tool_execution_id: execution_id.clone(),
                last_line: None,
                completed: true,
                status,
                pipeline: None,
                start_time: now,
                end_time: Some(now),
            })
        }

        // Log events without tool_execution_id are rendered as agent thoughts
        // (similar to how view_model/task_execution.rs handles them)
        CoreSessionEvent::Log {
            message,
            tool_execution_id: None,
            level,
            ..
        } => {
            use ah_domain_types::LogLevel;
            let thought = match level {
                LogLevel::Error => crate::l10n::tr(&ah_l10n::t!("Error: {$message}")),
                LogLevel::Warn => crate::l10n::tr(&ah_l10n::t!("Warning: {$message}")),
                LogLevel::Info => message.clone(),
                LogLevel::Debug | LogLevel::Trace => {
                    crate::l10n::tr(&ah_l10n::t!("Debug: {$message}"))
                }
            };
            Some(AgentActivityRow::AgentThought { thought })
        }
        // Log events with tool_execution_id are associated with specific tools,
        // but we don't have a good way to update existing tool rows here.
        // Status, FileRead, and RawAcpMessage events don't map to activity rows.
        CoreSessionEvent::Status { .. }
        | CoreSessionEvent::Log {
            tool_execution_id: Some(_),
            ..
        }
        | CoreSessionEvent::FileRead { .. }
        | CoreSessionEvent::RawAcpMessage { .. }
        | CoreSessionEvent::WorkspacePrepared { .. }
        | CoreSessionEvent::SubAgent { .. }
        | CoreSessionEvent::Delegation { .. }
        | CoreSessionEvent::Orchestration { .. } => None,
        CoreSessionEvent::ContextFiles {
            kind, total_count, ..
        } => Some(AgentActivityRow::AgentThought {
            thought: format!(
                "\u{1F4C4} {}",
                crate::l10n::tr(&ah_l10n::tn!(
                    "{$count} files in context ({$kind})",
                    "{$count} files in context ({$kind})",
                    count = *total_count,
                    comment = "kind is the kind of context files (a protocol word)."
                ))
            ),
        }),
        // Fine-grained command trace events are mapped to activity rows
        CoreSessionEvent::CommandStart {
            execution_id,
            executable,
            args,
            pid,
            ..
        } => {
            let command_str = if args.is_empty() {
                executable.clone()
            } else {
                format!("{} {}", executable, args.join(" "))
            };
            Some(AgentActivityRow::ToolUse {
                tool_name: format!("cmd[{}]", pid),
                command: None,
                tool_execution_id: execution_id.clone(),
                last_line: Some(command_str),
                completed: false,
                status: ToolStatus::Started,
                pipeline: None,
                start_time: std::time::Instant::now(),
                end_time: None,
            })
        }
        CoreSessionEvent::CommandChunk { .. } => {
            // CommandChunk events update existing entries rather than creating new ones
            // This is handled by process_activity_event
            None
        }
        CoreSessionEvent::CommandEnd { .. } => {
            // CommandEnd events update existing entries rather than creating new ones
            // This is handled by process_activity_event
            None
        }
        CoreSessionEvent::FileWrite { .. } => {
            // FileWrite events are logged but don't create new activity rows
            // They could be accumulated into a file operations summary
            None
        }
        CoreSessionEvent::AgentMessage {
            content,
            is_thinking,
            ..
        } => {
            // Agent messages are displayed as thought entries in the activity log
            // Both thinking and user-facing messages appear as thoughts in the TUI
            let formatted = if *is_thinking {
                format!("[thinking] {}", content)
            } else {
                content.clone()
            };
            Some(AgentActivityRow::AgentThought { thought: formatted })
        }
        CoreSessionEvent::AgentQuestion {
            request,
            kind,
            prompt,
            options,
            ..
        } => Some(AgentActivityRow::AgentQuestion(
            crate::view_model::task_execution::AgentQuestionRow {
                request: request.clone(),
                kind: *kind,
                prompt: prompt.clone(),
                options: options.clone(),
                cursor: 0,
                selected: Vec::new(),
                text: String::new(),
                answer: None,
            },
        )),
        // Plan, turn complete, LLM request and priority events don't map to
        // activity rows currently (a priority change re-sorts lists; it is not
        // agent activity); the account badge and wait-out countdown of account
        // events are session-header state, not activity rows (RAR6).
        CoreSessionEvent::Plan { .. }
        | CoreSessionEvent::TurnComplete { .. }
        | CoreSessionEvent::LlmRequest { .. }
        | CoreSessionEvent::SessionAccount { .. }
        | CoreSessionEvent::PriorityChanged { .. }
        // A usage record feeds the usage ledger, not the timeline; so does
        // the agent's session report.
        | CoreSessionEvent::LlmUsage { .. }
        | CoreSessionEvent::AgentSessionReport { .. }
        | CoreSessionEvent::CostLineage { .. }
        | CoreSessionEvent::PreventedHalts { .. } => None,
    }
}

/// Classify a `SessionEvent` for the `ah_timing` instrumentation. The
/// returned `event_kind` strings match the ones emitted at upstream
/// stages so the in-test analyzer can pair events across layers.
fn classify_session_event_for_timing(event: &SessionEvent) -> (&'static str, Option<String>) {
    use ah_rest_api_contract::SessionEvent as E;
    match event {
        E::Status(_) => ("status", None),
        E::ToolUse(tu) => (
            "tool_use",
            Some(String::from_utf8_lossy(&tu.tool_execution_id).to_string()),
        ),
        E::ToolResult(tr) => (
            "tool_result",
            Some(String::from_utf8_lossy(&tr.tool_execution_id).to_string()),
        ),
        E::FileRead(_) => ("file_read", None),
        E::FileEdit(_) => ("file_edit", None),
        E::Thought(_) => ("thought", None),
        E::Log(_) => ("log", None),
        E::UserInput(_) => ("user_input", None),
        _ => ("other", None),
    }
}

fn task_event_to_session_event(session_id: &str, event: &CoreSessionEvent) -> Option<SessionEvent> {
    match event {
        CoreSessionEvent::Thought {
            thought,
            reasoning,
            ts,
        } => Some(SessionEvent::thought(
            thought.clone(),
            reasoning.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Status { status, ts } => Some(SessionEvent::status(
            map_task_state(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Log {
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
        CoreSessionEvent::ToolUse {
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
        CoreSessionEvent::ToolResult {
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
        CoreSessionEvent::FileEdit {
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
        CoreSessionEvent::FileRead { file_path, ts } => Some(SessionEvent::file_read(
            file_path.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::UserInput { .. } => None,
        CoreSessionEvent::SandboxCommandStarted {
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
        CoreSessionEvent::SandboxCommandCompleted {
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
        CoreSessionEvent::RawAcpMessage {
            raw_json,
            method,
            ts,
            ..
        } => raw_acp_terminal_session_status(raw_json, method.as_deref())
            .map(|status| SessionEvent::status(status, ts.timestamp_millis() as u64)),
        CoreSessionEvent::WorkspacePrepared { .. } => None,
        CoreSessionEvent::Orchestration {
            kind: ah_domain_types::OrchestrationKind::ModelSelected,
            description,
            payload,
            ts,
            ..
        } => Some(SessionEvent::orchestration(
            "model_selected".to_owned(),
            Some(session_id.to_owned()),
            description.clone(),
            payload.as_ref().map(serde_json::Value::to_string),
            ts.timestamp_millis() as u64,
        )),
        // Harness events are handled by the REST API conversion in executor.rs
        CoreSessionEvent::SubAgent { .. }
        | CoreSessionEvent::Delegation { .. }
        | CoreSessionEvent::Orchestration { .. }
        | CoreSessionEvent::ContextFiles { .. } => None,
        // Fine-grained command trace events are not mapped to REST SessionEvents
        // They are internal events for local display only
        CoreSessionEvent::CommandStart { .. }
        | CoreSessionEvent::CommandChunk { .. }
        | CoreSessionEvent::CommandEnd { .. }
        | CoreSessionEvent::FileWrite { .. } => None,
        // AgentMessage events are captured for timeline but not converted to REST SessionEvents
        // They are internal events from PTY stream processing
        CoreSessionEvent::AgentMessage { .. } => None,
        // Plan and context usage events - convert to REST API format
        CoreSessionEvent::Plan {
            entries,
            is_update,
            ts,
        } => {
            let api_entries: Vec<ah_rest_api_contract::types::SessionPlanEntry> = entries
                .iter()
                .map(|e| {
                    let status_str = match e.status {
                        ah_core::PlanEntryStatus::Pending => "pending",
                        ah_core::PlanEntryStatus::InProgress => "in_progress",
                        ah_core::PlanEntryStatus::Completed => "completed",
                    };
                    let priority_str = match e.priority {
                        Some(1) => "high",
                        Some(2) => "medium",
                        Some(3) => "low",
                        _ => "medium",
                    };
                    ah_rest_api_contract::types::SessionPlanEntry {
                        content: e.content.as_bytes().to_vec(),
                        priority: priority_str.as_bytes().to_vec(),
                        status: status_str.as_bytes().to_vec(),
                    }
                })
                .collect();
            Some(SessionEvent::plan(
                api_entries,
                *is_update,
                ts.timestamp_millis() as u64,
            ))
        }
        CoreSessionEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ts,
        } => Some(SessionEvent::turn_complete(
            stop_reason,
            *input_tokens,
            *output_tokens,
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::LlmRequest {
            model,
            message_count,
            response_summary,
            has_tool_calls,
            usage,
            serving_credential_account,
            is_session_tied,
            ts,
        } => Some(SessionEvent::LlmRequest(
            ah_rest_api_contract::types::SessionLlmRequestEvent {
                model: model.clone().into_bytes(),
                message_count: *message_count,
                response_summary: response_summary.clone().into_bytes(),
                has_tool_calls: *has_tool_calls,
                usage: usage
                    .as_deref()
                    .map(ah_rest_api_contract::types::TokenUsage::from)
                    .map(std::sync::Arc::new),
                serving_credential_account: serving_credential_account
                    .as_ref()
                    .map(|a| a.clone().into_bytes()),
                is_session_tied: *is_session_tied,
                timestamp: ts.timestamp_millis() as u64,
                capture: None,
            },
        )),
        CoreSessionEvent::AgentQuestion {
            request,
            kind,
            prompt,
            options,
            ts,
        } => Some(SessionEvent::agent_question(
            request.clone(),
            *kind,
            prompt.clone(),
            options,
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::SessionAccount { event, ts } => Some(SessionEvent::from_account_event(
            event,
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::PriorityChanged { from, to, by, ts } => Some(
            SessionEvent::priority_changed(*from, *to, by, ts.timestamp_millis() as u64),
        ),
        CoreSessionEvent::LlmUsage { record, .. } => Some(SessionEvent::LlmUsage(
            ah_rest_api_contract::SessionLlmUsageEvent::from(&**record),
        )),
        CoreSessionEvent::AgentSessionReport { report, .. } => {
            Some(SessionEvent::AgentSessionReport(
                ah_rest_api_contract::SessionAgentSessionReportEvent::from(report),
            ))
        }
        // Resolved in the viewing process; it has no wire form.
        CoreSessionEvent::CostLineage { .. }
        // Published by a host TO a view; a view never emits it upstream.
        | CoreSessionEvent::PreventedHalts { .. } => None,
    }
}

fn raw_acp_terminal_session_status(raw_json: &str, method: Option<&str>) -> Option<SessionStatus> {
    let method_matches = method
        .map(|value| {
            let normalized = value.trim().to_ascii_lowercase();
            normalized.is_empty() || normalized.starts_with("session/update")
        })
        .unwrap_or(true);
    if !method_matches {
        return None;
    }

    let value = serde_json::from_str::<serde_json::Value>(raw_json).ok()?;
    raw_json_terminal_status(&value).or_else(|| raw_json_prompt_answer_status(&value, method))
}

fn raw_json_terminal_status(value: &serde_json::Value) -> Option<SessionStatus> {
    match value {
        serde_json::Value::Object(map) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for (key, nested) in map {
                if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason")
                {
                    if let Some(raw_reason) = nested.as_str() {
                        match stop_reason_to_terminal_status(raw_reason) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                if (key.eq_ignore_ascii_case("sessionUpdate")
                    || key.eq_ignore_ascii_case("session_update"))
                    && nested.as_str().is_some()
                {
                    if let Some(update) = nested.as_str() {
                        match session_update_to_terminal_status(update, Some(map)) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }

            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        serde_json::Value::Array(items) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for nested in items {
                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }
            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn raw_json_prompt_answer_status(
    value: &serde_json::Value,
    method: Option<&str>,
) -> Option<SessionStatus> {
    // Prompt answers are JSON-RPC responses (`id` + `result`) with no method.
    if method.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }

    let map = value.as_object()?;
    if map.get("id").is_none() || map.get("result").is_none() {
        return None;
    }
    if map.get("error").is_some_and(|value| !value.is_null()) {
        return None;
    }
    if map.get("method").is_some_and(|value| !value.is_null()) {
        return None;
    }
    // stopReason-based mapping remains authoritative.
    if raw_json_terminal_status(value).is_some() {
        return None;
    }

    if map.get("result").is_some_and(result_contains_non_tool_answer_content) {
        // Prompt answer without stopReason maps to Paused (idle-repromptable).
        // Completed is reserved for process exit to avoid blocking reprompt transitions.
        Some(SessionStatus::Paused)
    } else {
        None
    }
}

fn result_contains_non_tool_answer_content(result: &serde_json::Value) -> bool {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ContentOutcome {
        None,
        Answer,
        ToolCall,
    }

    fn merge_content_outcome(left: ContentOutcome, right: ContentOutcome) -> ContentOutcome {
        use ContentOutcome::{Answer, None, ToolCall};
        match (left, right) {
            (ToolCall, _) | (_, ToolCall) => ToolCall,
            (Answer, _) | (_, Answer) => Answer,
            _ => None,
        }
    }

    fn is_non_terminal_tool_type(compact_type: &str) -> bool {
        if matches!(
            compact_type,
            "tooluse"
                | "toolcall"
                | "functioncall"
                | "functiontoolcall"
                | "computeruse"
                | "computercall"
                | "mcpcall"
        ) {
            return true;
        }

        // ACP providers emit many variants for tool result/call envelopes
        // (e.g. function_call_output, tool_result). Treat all of them as
        // non-terminal so we do not emit terminal status mid-turn.
        let in_tool_family = compact_type.contains("tool")
            || compact_type.contains("function")
            || compact_type.contains("computer")
            || compact_type.contains("mcp");

        in_tool_family
            && (compact_type.contains("call")
                || compact_type.contains("use")
                || compact_type.contains("result")
                || compact_type.contains("output")
                || compact_type.contains("exec"))
    }

    fn is_textual_content_key(key: &str) -> bool {
        let compact = normalize_stop_reason(key)
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>();
        matches!(compact.as_str(), "text" | "outputtext" | "content")
    }

    fn scan_content_value(value: &serde_json::Value, key_hint: Option<&str>) -> ContentOutcome {
        match value {
            serde_json::Value::Array(items) => scan_content_array(items, key_hint),
            serde_json::Value::Object(map) => scan_content_object(map),
            serde_json::Value::String(text) => {
                if key_hint.is_some_and(is_textual_content_key) && !text.trim().is_empty() {
                    ContentOutcome::Answer
                } else {
                    ContentOutcome::None
                }
            }
            _ => ContentOutcome::None,
        }
    }

    fn scan_content_array(content: &[serde_json::Value], key_hint: Option<&str>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;
        for block in content {
            outcome = merge_content_outcome(outcome, scan_content_value(block, key_hint));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }
        outcome
    }

    fn scan_content_object(map: &serde_json::Map<String, serde_json::Value>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;

        if let Some(block_type) = map.get("type").and_then(|value| value.as_str()) {
            let compact = normalize_stop_reason(block_type)
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>();
            if is_non_terminal_tool_type(compact.as_str()) {
                return ContentOutcome::ToolCall;
            }
        }

        for (key, value) in map {
            if key.eq_ignore_ascii_case("type") {
                continue;
            }

            if is_textual_content_key(key)
                && value.as_str().is_some_and(|text| !text.trim().is_empty())
            {
                outcome = merge_content_outcome(outcome, ContentOutcome::Answer);
                continue;
            }

            outcome = merge_content_outcome(outcome, scan_content_value(value, Some(key.as_str())));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }

        outcome
    }

    let Some(result_obj) = result.as_object() else {
        return false;
    };

    scan_content_object(result_obj) == ContentOutcome::Answer
}

fn stop_reason_to_terminal_status(value: &str) -> Option<SessionStatus> {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Non-terminal stop reasons should keep the task in running state.
        "tooluse" => None,
        // Explicit cancellation should map to cancelled status.
        "cancelled" | "canceled" => Some(SessionStatus::Cancelled),
        // Explicit failures should map to failed status.
        "failed" | "error" | "aborted" => Some(SessionStatus::Failed),
        // Turn-complete stop reasons map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks subsequent Running transitions on reprompt.
        // Only process exit should emit Completed.
        "endturn" | "maxtokens" | "maxturnrequests" | "refusal" | "completed" | "contextlimit"
        | "stopsequence" => Some(SessionStatus::Paused),
        // Unknown stop reasons default to idle-repromptable.
        _ => Some(SessionStatus::Paused),
    }
}

fn session_update_to_terminal_status(
    value: &str,
    context: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<SessionStatus> {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Turn-complete / idle session updates map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks Running transitions on reprompt.
        "sessioncomplete"
        | "turncomplete"
        | "turnended"
        | "promptanswered"
        | "idle"
        | "waitingforinput"
        | "waitingfornextprompt"
        | "waitingforreprompt"
        | "awaitinginput"
        | "awaitinguserinput"
        | "readyforinput"
        | "readyfornextprompt"
        | "readyforreprompt" => Some(SessionStatus::Paused),
        // Access point emits session_ended with success/exitCode metadata.
        "sessionended" => {
            if let Some(map) = context {
                if let Some(success) = map.get("success").and_then(|v| v.as_bool()) {
                    return Some(if success {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(exit_code) = map
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .or_else(|| map.get("exit_code").and_then(|v| v.as_i64()))
                {
                    return Some(if exit_code == 0 {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(reason) = map.get("reason").and_then(|v| v.as_str()) {
                    let reason_compact = normalize_stop_reason(reason)
                        .chars()
                        .filter(|ch| ch.is_ascii_alphanumeric())
                        .collect::<String>();
                    if matches!(
                        reason_compact.as_str(),
                        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled"
                    ) {
                        return Some(SessionStatus::Cancelled);
                    }
                    if matches!(
                        reason_compact.as_str(),
                        "failed"
                            | "error"
                            | "processerror"
                            | "sessionfailed"
                            | "sessionerror"
                            | "aborted"
                    ) {
                        return Some(SessionStatus::Failed);
                    }
                }
            }
            Some(SessionStatus::Completed)
        }
        // Explicit cancellation/failure updates.
        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled" => {
            Some(SessionStatus::Cancelled)
        }
        "failed" | "error" | "sessionfailed" | "sessionerror" | "aborted" => {
            Some(SessionStatus::Failed)
        }
        _ => None,
    }
}

fn normalize_stop_reason(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_is_alnum = false;
    let mut prev_is_lower = false;

    for ch in value.trim().chars() {
        if ch == '-' || ch == ' ' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch == '_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch.is_ascii_uppercase() && prev_is_alnum && prev_is_lower && !out.ends_with('_') {
            out.push('_');
        }

        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_is_alnum = true;
            prev_is_lower = ch.is_ascii_lowercase();
        } else {
            prev_is_alnum = false;
            prev_is_lower = false;
        }
    }

    out.trim_matches('_').to_string()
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

/// Convert an ACP turn-level status into the process-level status for
/// `ah acp client --non-interactive`.
///
/// ACP `end_turn` is represented as `TaskState::Paused` while the agent is
/// still repromptable. In non-interactive mode there will be no follow-up
/// prompt, so that same idle turn is the successful terminal state of this
/// CLI process.
fn non_interactive_final_status(event: &CoreSessionEvent) -> Option<TaskState> {
    let CoreSessionEvent::Status { status, .. } = event else {
        return None;
    };

    match status {
        TaskState::Paused | TaskState::Completed | TaskState::Merged => Some(TaskState::Completed),
        TaskState::Failed | TaskState::Cancelled | TaskState::Stopped => Some(*status),
        _ => None,
    }
}

fn client_final_status(event: &CoreSessionEvent, one_turn: bool) -> Option<TaskState> {
    let status = non_interactive_final_status(event)?;
    (one_turn
        || matches!(
            status,
            TaskState::Failed | TaskState::Cancelled | TaskState::Stopped
        ))
    .then_some(status)
}

async fn spawn_task_event_forwarder(
    socket_path: String,
    session_id: String,
) -> anyhow::Result<Option<tokio::sync::mpsc::UnboundedSender<CoreSessionEvent>>> {
    // When `AH_TASK_MANAGER_DIRECT_SOCKET=1` is set, we bypass the M13a
    // DaemonSessionClient routing and stream `TaskManagerMessage::SessionEvent`
    // frames directly to the recorder/launcher's task-manager socket. This
    // path is what `LocalTaskHarness` relies on: the harness doesn't run a
    // daemon, it owns a `GenericLocalTaskManager` whose listener path is
    // exported via `AH_TASK_MANAGER_SOCKET`. With M13a's daemon-only routing,
    // the launcher's structured events never reached the harness's task
    // manager (events went to a daemon that did not exist), so tests saw
    // only PTY-derived `Log` events. Restoring the direct path here is purely
    // additive — daemon-mode users hit the daemon branch below unchanged.
    let prefer_direct = std::env::var("AH_TASK_MANAGER_DIRECT_SOCKET")
        .ok()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    if prefer_direct {
        anyhow::ensure!(
            !socket_path.is_empty(),
            "direct task-manager socket path is empty"
        );
        let owner = DirectSocketOwner::from_env();
        tracing::info!(
            socket = %socket_path,
            %session_id,
            ?owner,
            "ACP client task events take the direct task-manager route"
        );
        let wait = DirectSocketWait::new(owner, tokio::time::Instant::now());
        return spawn_direct_socket_forwarder(socket_path, session_id, wait).await.map(Some);
    }

    let daemon = daemon_route_options();
    tracing::info!(
        %session_id,
        pid_file = %daemon.pid_file_path.display(),
        "ACP client task events take the daemon-client route"
    );
    let client = open_daemon_route_client(&session_id, daemon);
    Ok(Some(spawn_task_event_forwarder_with_client(
        client, session_id,
    )))
}

/// The daemon an ACP client reports its session's events to when no direct
/// task-manager socket was requested, and how it starts one it does not find:
/// the recorder's own discovery
/// ([`crate::record::recording_daemon_ensure_options`]), whose spawn runs the
/// hidden `ah daemon serve --daemon-child` with the PID file, control socket
/// and log it discovers (`specs/Auto-Daemonization.md` AD-AREQ7).
///
/// The task-event and command-trace forwarders used to pass the bare `ah`
/// executable as the whole spawn argv. A client that found no daemon then
/// started `ah` with no arguments: the interactive dashboard, which opens a
/// tmux session of its own, outlives the agent session that started it, and
/// auto-starts (and keeps restarting) a daemon itself. A real-agent test cell
/// that removed its throwaway home found that daemon recreated there
/// afterwards.
///
/// A recorded launch whose daemon publishes no task-manager socket (the one
/// recorded launch left on this route, `specs/ACP.md` § "Which daemon a
/// recorded launch reports to") names its daemon ([`AcpClientDaemon`]):
/// `ah agent start` scrubbed `AH_HOME` and `AH_DAEMON_*` before starting this
/// client, so this
/// process's own discovery would resolve the platform default of whatever
/// `HOME` it runs with. Outside the test harness a local task window's launch
/// runs with the user's real `HOME` (`GenericLocalTaskManager::build_pane_env_vars`;
/// under the harness it gets the test's own `HOME`), so a launch under an
/// isolated `AH_HOME` had its client start a second daemon in the user's own
/// state root, with the user's configuration, which the launch's supervised
/// tree did not always retire. Unrecorded clients keep their own discovery.
fn daemon_route_options() -> ah_server::client::EnsureDaemonOptions {
    daemon_route_options_for(AcpClientDaemon::from_env())
}

/// [`daemon_route_options`] for an injected handed-over daemon.
fn daemon_route_options_for(
    launch_daemon: Option<AcpClientDaemon>,
) -> ah_server::client::EnsureDaemonOptions {
    match launch_daemon {
        Some(daemon) => {
            crate::record::recording_daemon_ensure_options_at(daemon.pid_file, daemon.control_sock)
        }
        None => crate::record::recording_daemon_ensure_options(),
    }
}

/// Open the daemon-client route's session client on `daemon`
/// ([`daemon_route_options`]).
fn open_daemon_route_client(
    session_id: &str,
    daemon: ah_server::client::EnsureDaemonOptions,
) -> ah_server::recorder::DaemonSessionClient {
    ah_server::recorder::DaemonSessionClient::open(
        session_id.to_string(),
        daemon.pid_file_path,
        daemon.control_sock_path,
        daemon.spawn_args,
        daemon.spawn_env,
    )
}

/// Who owns the direct route's task-manager socket. That decides how long a
/// socket that is not accepting connections yet is worth waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DirectSocketOwner {
    /// The caller that requested the route bound the socket before spawning
    /// this client (the REST executor, `LocalTaskHarness`), so a missing
    /// socket means that caller is gone.
    Caller,
    /// The daemon recorded in `pid_file`: a recorded ACP launch reporting to
    /// the daemon's own socket (`ah agent start` names the daemon in
    /// [`TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV`]). On a cold start
    /// the recorder that is this process's parent is still spawning that
    /// daemon, so the socket appears only after this client started.
    ///
    /// `recorder_spawns` is whether the recorder starts that daemon itself
    /// when none runs. It does not under
    /// [`ah_server::client::NO_AUTOSPAWN_ENV_VAR`] (the hot-upgrade adoption
    /// and test switch, inherited from the recorder): the recorder then only
    /// waits — for the whole discovery budget — for a daemon somebody else
    /// starts, and holds no spawn lock meanwhile, so "no daemon running or
    /// starting" is the expected state of that wait, not a sign that nothing
    /// will bind the socket.
    ///
    /// `launch_observed` is whether `ah agent start` could observe that
    /// daemon's state when it chose the route
    /// ([`TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV`]). It decides what
    /// this client makes of a view of the daemon with no lock file in it
    /// ([`ah_server::client::DaemonStartState::Unobservable`]): with the
    /// launch having seen the daemon's state, the view is one a sandbox hides
    /// and is waited out like a daemon being started; without, no daemon was
    /// ever run or started there, and it is no daemon running or being
    /// started.
    ///
    /// [`TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV`]: ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV
    /// [`TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV`]: ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV
    Daemon {
        pid_file: PathBuf,
        recorder_spawns: bool,
        launch_observed: bool,
    },
}

impl DirectSocketOwner {
    fn from_env() -> Self {
        Self::from_vars(|name| std::env::var_os(name))
    }

    /// [`Self::from_env`] over any variable lookup, so the decision can be
    /// pinned without mutating the process environment.
    fn from_vars(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        match var(ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV) {
            Some(pid_file) if !pid_file.is_empty() => Self::Daemon {
                pid_file: PathBuf::from(pid_file),
                // Read exactly as the recorder's own discovery reads it
                // (`ah_server::client::ensure_daemon_running`): set at all
                // means set.
                recorder_spawns: var(ah_server::client::NO_AUTOSPAWN_ENV_VAR).is_none(),
                // Only `ah agent start` sets it, to `1`; anything else (an
                // older launcher) is a launch that did not see the daemon.
                launch_observed: var(
                    ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV,
                )
                .is_some_and(|observed| observed == "1"),
            },
            _ => Self::Caller,
        }
    }
}

/// How long a caller-owned direct socket may refuse connections.
///
/// Such a caller binds its socket before it spawns this client, and nothing
/// starts it on the client's behalf: a missing or refusing socket means the
/// caller exited (or is restarting its listener). Before the direct route
/// learned to wait at all, this was a failure on the first attempt; a few
/// seconds rides out a listener being re-bound and a host too loaded to
/// schedule it, without making a client whose server died sit silent for the
/// two minutes a cold daemon is granted.
const CALLER_SOCKET_CONNECT_BUDGET: Duration = Duration::from_secs(5);

/// Longest a daemon-owned direct socket is waited for while the daemon is
/// running or being started: the budget the recorder itself grants the same
/// daemon to come up ([`ah_server::client::daemon_discovery_timeout`]),
/// since a cold start under load runs the full migration set before it binds.
fn daemon_socket_connect_budget() -> Duration {
    ah_server::client::daemon_discovery_timeout()
}

/// How long no daemon may be running *or* being started before the wait for
/// its socket gives up.
///
/// A daemon holds its instance lock from the first moments of its start, and
/// the recorder holds the spawn lock while it spawns — and respawns, with at
/// most 2 s of backoff — a daemon that died during initialisation
/// (`ah_server::client::ensure_daemon_running`). Seeing neither is short-lived
/// only in the gaps between those: before the recorder first tries, or after a
/// recorder's bounded send gave up on a slow discovery and before its next
/// event retries it. The grace covers those gaps with room for a loaded host;
/// past it, nothing is going to bind the socket.
const DAEMON_ABSENCE_GRACE: Duration = Duration::from_secs(10);

/// How many attempts to start the daemon may end without a running daemon
/// before the wait for its socket gives up.
///
/// One attempt is one discovery by the recorder: it already respawns a daemon
/// that exits during initialisation up to five times while holding the spawn
/// lock, so an attempt that ends with no daemon running is five failed starts.
/// A recorder whose daemon cannot start (an unopenable database, a broken
/// binary) keeps retrying on every event it sends, a few seconds apart, so
/// the absence grace alone would never expire. A single ended attempt can be
/// benign — a send gave up on a discovery whose daemon had not yet taken its
/// instance lock — so it takes a second.
const DAEMON_ENDED_START_ATTEMPTS_LIMIT: u32 = 2;

/// Longest pause between two connect attempts while waiting for the socket.
const DIRECT_SOCKET_RETRY_CEILING: Duration = Duration::from_millis(500);

/// Whether a failed connect can still succeed later: the socket file does not
/// exist yet (`ENOENT`), or exists but nobody accepts on it yet
/// (`ECONNREFUSED`: a stale file a starting daemon has yet to replace, or a
/// listener mid-restart). Anything else — permissions, a path that is not a
/// socket — will not fix itself and fails at once.
fn direct_socket_may_still_appear(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

/// What one look at the socket's owner decided.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DirectSocketWaitStep {
    /// Try to connect again after a pause.
    Retry,
    /// Stop waiting; the reason says why nothing is going to accept.
    GiveUp(String),
}

/// The decisions of a wait for the direct route's socket, separated from the
/// clock and the filesystem so each give-up rule can be pinned on its own.
#[derive(Debug)]
struct DirectSocketWait {
    owner: DirectSocketOwner,
    started: tokio::time::Instant,
    budget: Duration,
    absence_grace: Duration,
    /// Last time the daemon was seen running or being started (or could not
    /// be observed at all); the absence grace runs from here.
    last_daemon_activity: tokio::time::Instant,
    /// Whether the previous observation saw a daemon running or starting.
    daemon_active: bool,
    /// How many times a running or starting daemon was followed by none:
    /// attempts to start the daemon that ended without one running.
    ended_start_attempts: u32,
    /// The pid of a daemon seen running during this wait, if any (`None`
    /// inside when it had not published its PID file yet).
    daemon_seen: Option<Option<u32>>,
    last_state: Option<ah_server::client::DaemonStartState>,
}

impl DirectSocketWait {
    fn new(owner: DirectSocketOwner, started: tokio::time::Instant) -> Self {
        let budget = match owner {
            DirectSocketOwner::Caller => CALLER_SOCKET_CONNECT_BUDGET,
            DirectSocketOwner::Daemon { .. } => daemon_socket_connect_budget(),
        };
        Self {
            owner,
            started,
            budget,
            absence_grace: DAEMON_ABSENCE_GRACE,
            last_daemon_activity: started,
            daemon_active: false,
            ended_start_attempts: 0,
            daemon_seen: None,
            last_state: None,
        }
    }

    #[cfg(test)]
    fn with_limits(mut self, budget: Duration, absence_grace: Duration) -> Self {
        self.budget = budget;
        self.absence_grace = absence_grace;
        self
    }

    fn deadline(&self) -> tokio::time::Instant {
        self.started + self.budget
    }

    /// Decide, after a connect to `socket` failed with a retryable error at
    /// `now`, whether to keep waiting. `daemon` is what the owner's PID file
    /// and locks said at that moment (`None` for a caller-owned socket).
    fn assess(
        &mut self,
        now: tokio::time::Instant,
        socket: &Path,
        daemon: Option<ah_server::client::DaemonStartState>,
    ) -> DirectSocketWaitStep {
        use ah_server::client::DaemonStartState;

        let elapsed = now.saturating_duration_since(self.started);
        let pid_file = match &self.owner {
            DirectSocketOwner::Caller => {
                return if elapsed >= self.budget {
                    DirectSocketWaitStep::GiveUp(format!(
                        "waited {elapsed:.1?} for it; its owner binds it before starting this \
                         client, so it is gone"
                    ))
                } else {
                    DirectSocketWaitStep::Retry
                };
            }
            DirectSocketOwner::Daemon { pid_file, .. } => pid_file.clone(),
        };
        let recorder_spawns = matches!(
            self.owner,
            DirectSocketOwner::Daemon {
                recorder_spawns: true,
                ..
            }
        );
        let launch_observed = matches!(
            self.owner,
            DirectSocketOwner::Daemon {
                launch_observed: true,
                ..
            }
        );
        let Some(daemon) = daemon else {
            return DirectSocketWaitStep::Retry;
        };
        if self.last_state.as_ref() != Some(&daemon) {
            tracing::info!(
                socket = %socket.display(),
                pid_file = %pid_file.display(),
                state = ?daemon,
                ?elapsed,
                "waiting for the daemon's task-manager socket"
            );
        }
        self.last_state = Some(daemon.clone());
        let waited_for = |reason: String| {
            DirectSocketWaitStep::GiveUp(format!(
                "waited {elapsed:.1?} for the daemon (PID file {}) to bind it; {reason}",
                pid_file.display()
            ))
        };
        let seen_pid =
            |seen: Option<u32>| seen.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
        match &daemon {
            DaemonStartState::Running {
                published: Some(published),
            } if !published.task_manager_socks().iter().any(|served| {
                // Either socket of an `AH_HOME` daemon (AD-AREQ10).
                ah_core::task_manager_wire::same_socket_path(served, socket)
            }) =>
            {
                return waited_for(match published.preferred_task_manager_sock() {
                    Some(served) => format!(
                        "the running daemon (pid {}) serves task-manager socket {} instead",
                        published.pid,
                        served.display()
                    ),
                    None => format!(
                        "the running daemon (pid {}) serves no task-manager socket",
                        published.pid
                    ),
                });
            }
            DaemonStartState::Running { published } => {
                self.daemon_seen = Some(published.as_ref().map(|published| published.pid));
                self.daemon_active = true;
                self.last_daemon_activity = now;
            }
            DaemonStartState::Starting => {
                self.daemon_active = true;
                self.last_daemon_activity = now;
            }
            // No lock file is visible from here, but the launch saw the
            // daemon's state: a sandbox hides it from this client, which can
            // no longer tell a daemon being started from one that is gone,
            // and waits as for the former.
            DaemonStartState::Unobservable if launch_observed => {
                self.last_daemon_activity = now;
            }
            // With auto-spawn disabled the recorder waits its whole discovery
            // budget for a daemon somebody else starts (a hot-upgrade
            // successor rebinding, a test harness), without holding the spawn
            // lock: absence is what that wait looks like, and the daemon that
            // ends it may well follow one that exited. Wait as long as the
            // recorder does — this budget is the recorder's discovery budget —
            // instead of giving up on a launch the recorder would still
            // complete.
            //
            // An unobservable daemon the launch did not see either is one
            // nobody has run or started at its PID file yet: no daemon running
            // or being started, like an absent one. Waited for only through
            // the same absence grace, which covers a recorder that has not yet
            // taken the spawn lock; before this it was waited for until the
            // budget, past the ACP client's watchdog.
            DaemonStartState::Absent | DaemonStartState::Unobservable if !recorder_spawns => {}
            DaemonStartState::Absent | DaemonStartState::Unobservable => {
                if std::mem::take(&mut self.daemon_active) {
                    self.ended_start_attempts += 1;
                }
                let attempts = self.ended_start_attempts;
                let absent_for = now.saturating_duration_since(self.last_daemon_activity);
                if attempts >= DAEMON_ENDED_START_ATTEMPTS_LIMIT {
                    return waited_for(match self.daemon_seen {
                        Some(pid) => format!(
                            "the daemon{} exited without binding it, and {attempts} attempts to \
                             start one have ended without a daemon running",
                            seen_pid(pid)
                        ),
                        None => format!(
                            "every daemon started for it exited before binding it: {attempts} \
                             attempts to start one ended without a daemon running (the daemon's \
                             log says why)"
                        ),
                    });
                }
                if absent_for >= self.absence_grace {
                    return waited_for(match self.daemon_seen {
                        Some(pid) => format!(
                            "the daemon{} exited without binding it, and no daemon has been \
                             running or starting for {absent_for:.1?}",
                            seen_pid(pid)
                        ),
                        None => format!(
                            "no daemon has been running or starting for {absent_for:.1?}; the \
                             daemon never started{}",
                            if daemon == DaemonStartState::Unobservable {
                                " (no daemon lock file exists beside its PID file)"
                            } else {
                                ""
                            }
                        ),
                    });
                }
            }
        }
        if elapsed >= self.budget {
            return waited_for(format!(
                "timed out while the daemon was still {}",
                match daemon {
                    DaemonStartState::Running { .. } => "running without binding it",
                    DaemonStartState::Starting => "being started",
                    DaemonStartState::Unobservable =>
                        "unobservable from here (no daemon lock files are visible)",
                    DaemonStartState::Absent if !recorder_spawns =>
                        "absent, and daemon auto-spawn is disabled (AH_DAEMON_CLIENT_NO_AUTOSPAWN)",
                    DaemonStartState::Absent => "absent",
                }
            ));
        }
        DirectSocketWaitStep::Retry
    }
}

/// Connect to the direct task-manager socket, waiting while `wait` says a
/// socket that is not accepting connections yet can still appear. `observe`
/// reports on the owning daemon (production:
/// [`ah_server::client::observe_daemon_start`]).
///
/// Nothing is sent before this returns — the forwarder is set up before the
/// ACP child starts — so waiting can neither lose nor reorder events.
async fn connect_direct_task_manager_socket(
    socket_path: &Path,
    mut wait: DirectSocketWait,
    observe: impl Fn(&Path) -> ah_server::client::DaemonStartState,
) -> anyhow::Result<ah_core::task_manager_ipc::BoxedIpcStream> {
    let mut pause = Duration::from_millis(20);
    let mut waited = false;
    loop {
        let error = match ah_core::task_manager_ipc::connect(socket_path).await {
            Ok(stream) => {
                if waited {
                    tracing::info!(
                        socket = %socket_path.display(),
                        waited = ?wait.started.elapsed(),
                        "direct task-manager socket became available"
                    );
                }
                return Ok(stream);
            }
            Err(error) if direct_socket_may_still_appear(&error) => error,
            Err(error) => return Err(error.into()),
        };
        let daemon = match &wait.owner {
            DirectSocketOwner::Caller => None,
            DirectSocketOwner::Daemon { pid_file, .. } => Some(observe(pid_file)),
        };
        let now = tokio::time::Instant::now();
        if let DirectSocketWaitStep::GiveUp(reason) = wait.assess(now, socket_path, daemon) {
            anyhow::bail!("{reason} (last connect error: {error})");
        }
        if !waited {
            tracing::info!(
                socket = %socket_path.display(),
                owner = ?wait.owner,
                %error,
                budget = ?wait.budget,
                "waiting for the direct task-manager socket to appear"
            );
            waited = true;
        }
        // Never sleep past the deadline; the attempt after the last sleep is
        // the final one.
        let remaining = wait.deadline().saturating_duration_since(now);
        tokio::time::sleep(pause.min(remaining).max(Duration::from_millis(1))).await;
        pause = (pause * 2).min(DIRECT_SOCKET_RETRY_CEILING);
    }
}

/// Stream `CoreSessionEvent`s straight to the task-manager socket (no
/// daemon hop). Used by `LocalTaskHarness` and other in-process callers
/// that already own a `GenericLocalTaskManager` and don't want the
/// daemon's reconnect-with-resume loop in the middle, and by recorded ACP
/// launches whose recorder reports to the daemon owning this socket.
///
/// Waits for the socket to accept connections as long as `wait` says it can
/// still appear (see [`DirectSocketWait`]), then fails, saying why: a
/// requested direct route never silently degrades into dropping events.
async fn spawn_direct_socket_forwarder(
    socket_path: String,
    session_id: String,
    wait: DirectSocketWait,
) -> anyhow::Result<tokio::sync::mpsc::UnboundedSender<CoreSessionEvent>> {
    use ah_core::task_manager_wire::{
        RUNNER_PROTOCOL_VERSION_CURRENT, RegisterRunnerPayload, TaskManagerMessage,
    };

    let socket_pathbuf = std::path::PathBuf::from(&socket_path);
    let stream = connect_direct_task_manager_socket(
        &socket_pathbuf,
        wait,
        ah_server::client::observe_daemon_start,
    )
    .await
    .map_err(|error| {
        // One line that carries the reason: the recorder relays only the
        // outermost message of a failed client.
        anyhow::anyhow!(
            "connect direct task-manager socket {socket_path} for session {session_id}: {error:#}"
        )
    })?;
    let (_reader, mut writer) = tokio::io::split(stream);
    TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
        session_id: session_id.as_bytes().to_vec(),
        runner_protocol_version: RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut writer)
    .await
    .context("register direct task-event runner")?;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CoreSessionEvent>();
    let session_id_for_task = session_id.clone();
    tokio::spawn(async move {
        tracing::debug!(
            socket = %socket_path,
            session_id = %session_id_for_task,
            "direct socket forwarder: handshake complete"
        );

        while let Some(event) = rx.recv().await {
            if let Some(api_event) = task_event_to_session_event(&session_id_for_task, &event) {
                let (event_kind, tool_id) = classify_session_event_for_timing(&api_event);
                tracing::debug!(
                    target: "ah_timing",
                    stage = "forward_socket",
                    session_id = %session_id_for_task,
                    event_kind = event_kind,
                    tool_execution_id = tool_id.as_deref().unwrap_or(""),
                    "task-event forwarder: forwarding SessionEvent over direct socket"
                );
                let msg = TaskManagerMessage::SessionEvent(api_event);
                if let Err(e) = msg.write_to(&mut writer).await {
                    tracing::debug!(
                        socket = %socket_path,
                        session_id = %session_id_for_task,
                        error = %e,
                        "direct socket forwarder: write failed; exiting"
                    );
                    break;
                }
            }
        }
    });
    Ok(tx)
}

/// Drive `DaemonSessionClient` from an unbounded channel of
/// `CoreSessionEvent`s. The caller owns construction of the client (which
/// in tests lets us inject an in-process daemon).
fn spawn_task_event_forwarder_with_client(
    mut client: ah_server::recorder::DaemonSessionClient,
    session_id: String,
) -> tokio::sync::mpsc::UnboundedSender<CoreSessionEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CoreSessionEvent>();

    tracing::debug!(
        session_id = %session_id,
        "task-event forwarder: routing through DaemonSessionClient"
    );

    // The session's account handoff is numbered in this stream
    // (`ah_server::producer_account_handoff`).
    let mut account_handoff =
        ah_server::producer_account_handoff::ProducerAccountHandoff::from_environment(&session_id);
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if let Some(session_event) = task_event_to_session_event(&session_id, &event) {
                if let Err(err) =
                    client.send_with_account_handoff(&mut account_handoff, session_event).await
                {
                    // M9 client owns reconnect-with-resume internally;
                    // a hard error here is rare and we keep draining the
                    // channel so the producer side doesn't stall.
                    tracing::warn!(error = %err, "DaemonSessionClient::send failed");
                }
            }
        }
        if let Err(err) = client.close().await {
            tracing::debug!(error = %err, "DaemonSessionClient::close errored");
        }
    });

    tx
}

const PROMPT_SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(30);
const PROMPT_SOCKET_QUEUE_TIMEOUT: Duration = Duration::from_secs(5);
const PROMPT_SOCKET_QUEUE_CAPACITY: usize = 8;

#[derive(Debug)]
struct SocketPrompt {
    operation_id: String,
    text: String,
    completed: tokio::sync::oneshot::Sender<Result<(), String>>,
}

/// Open a side connection to the task-manager socket and forward stable prompt
/// operations through a bounded queue to the ACP dispatch loop.
///
/// `LocalTaskHarness::send_prompt` and the daemon RPC write
/// `TaskManagerMessage::SendPromptOperation` only to registered prompt
/// subscribers. This reader drives the inverse path: it dials the same
/// task-manager socket, writes the typed prompt-subscriber handshake, then loops
/// translating stable prompt operations into prompts for the existing
/// `prompt_rx` consumer in `run_acp_client`.
///
/// The connection is intentionally separate from the per-session recorder
/// or `DaemonSessionClient` connections — those are one-way (recorder →
/// task manager). This connection is purely a *reverse* listener; we never
/// write events back over it. If the socket is not accepting connections
/// (no LocalTaskManager listening, e.g. when launched by the daemon's
/// recorder pathway), registration fails and a headless caller retains its
/// one-shot EndTurn policy. The same connection returns the consumer
/// acknowledgement.
#[cfg(test)]
async fn spawn_send_prompt_socket_reader(
    socket_path: String,
    session_id: String,
    prompt_tx: tokio::sync::mpsc::Sender<SocketPrompt>,
    replay_cache: ah_core::structured_prompt::PromptOperationReplayCache,
) {
    let stream = match connect_send_prompt_socket(&socket_path, &session_id).await {
        Ok(stream) => stream,
        Err(error) => {
            tracing::debug!(
                socket = %socket_path,
                session_id = %session_id,
                %error,
                "send-prompt reader: registration failed"
            );
            return;
        }
    };
    run_send_prompt_socket_reader(
        stream,
        session_id,
        prompt_tx,
        replay_cache,
        tokio_util::sync::CancellationToken::new(),
    )
    .await;
}

// The turn-control link is shared with the launcher that drives an ACP
// agent itself (`ah agent start`'s task-manager forwarding).
use ah_agents::turn_control::{
    TurnControl, connect as connect_turn_control, run_reader as run_turn_control_reader,
};

/// While the client interrupted the agent's turn, the agent's answer to it
/// (`stopReason: cancelled`, which the ACP session reports as
/// `Status { Cancelled }`) is the end of that turn, not of the session: it
/// reads as an ordinary turn end (`Paused`, `end_turn`), so the session stays
/// and waits for its next prompt (`specs/REST-Service/API.md` § Interrupt the
/// Current Turn). Returns the event to pass on, and whether it ended the
/// interrupted turn.
fn interrupted_turn_end(event: CoreSessionEvent) -> (CoreSessionEvent, bool) {
    match event {
        CoreSessionEvent::Status {
            status: TaskState::Cancelled,
            ts,
        } => (
            CoreSessionEvent::Status {
                status: TaskState::Paused,
                ts,
            },
            true,
        ),
        CoreSessionEvent::RawAcpMessage {
            raw_json,
            method,
            session_id,
            ts,
        } => {
            let rewritten = serde_json::from_str::<serde_json::Value>(&raw_json)
                .ok()
                .filter(|value| {
                    value
                        .pointer("/result/stopReason")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|reason| reason == "cancelled" || reason == "canceled")
                })
                .map(|mut value| {
                    value["result"]["stopReason"] = serde_json::Value::from("end_turn");
                    value.to_string()
                });
            let ended = rewritten.is_some();
            (
                CoreSessionEvent::RawAcpMessage {
                    raw_json: rewritten.unwrap_or(raw_json),
                    method,
                    session_id,
                    ts,
                },
                ended,
            )
        }
        other => (other, false),
    }
}

async fn connect_send_prompt_socket(
    socket_path: &str,
    session_id: &str,
) -> anyhow::Result<ah_core::task_manager_ipc::BoxedIpcStream> {
    use ah_core::task_manager_ipc::connect_trusted;
    use ah_core::task_manager_wire::TaskManagerMessage;

    let socket_pathbuf = std::path::PathBuf::from(socket_path);
    // The task manager's prompts become the agent's turns: never take them
    // from a listener a sandboxed process bound at this path.
    let mut stream =
        tokio::time::timeout(PROMPT_SOCKET_IO_TIMEOUT, connect_trusted(&socket_pathbuf))
            .await
            .map_err(|_| anyhow::anyhow!("structured-prompt socket connect timed out"))?
            .context("connect structured-prompt socket")?;
    let registration = TaskManagerMessage::RegisterPromptSubscriber(session_id.as_bytes().to_vec());
    tokio::time::timeout(PROMPT_SOCKET_IO_TIMEOUT, registration.write_to(&mut stream))
        .await
        .map_err(|_| anyhow::anyhow!("structured-prompt registration write timed out"))?
        .context("write structured-prompt registration")?;
    match tokio::time::timeout(
        PROMPT_SOCKET_IO_TIMEOUT,
        TaskManagerMessage::read_from(&mut stream),
    )
    .await
    {
        Ok(Ok(TaskManagerMessage::PromptSubscriberReady(1))) => Ok(stream),
        Ok(Ok(other)) => {
            anyhow::bail!("unexpected structured-prompt registration acknowledgement: {other:?}")
        }
        Ok(Err(error)) => Err(error).context("read structured-prompt registration acknowledgement"),
        Err(_) => anyhow::bail!("structured-prompt registration acknowledgement timed out"),
    }
}

/// Serve stable prompt operations from `stream` until it ends or `stop` is
/// cancelled. `stop` only ends the wait for the NEXT frame: an operation
/// already read is carried through to its acknowledgement, so a prompt the
/// dispatch loop delivered is acknowledged as delivered even when the session
/// ends right after it (see [`close_prompt_socket_reader`]).
async fn run_send_prompt_socket_reader(
    mut stream: ah_core::task_manager_ipc::BoxedIpcStream,
    session_id: String,
    prompt_tx: tokio::sync::mpsc::Sender<SocketPrompt>,
    replay_cache: ah_core::structured_prompt::PromptOperationReplayCache,
    stop: tokio_util::sync::CancellationToken,
) {
    use ah_core::structured_prompt::{PromptOperationReplay, PromptWriteOutcome};
    use ah_core::task_manager_wire::{PromptDeliveryAckPayload, TaskManagerMessage};

    tracing::debug!(
        session_id = %session_id,
        "send-prompt reader: connected and handshake complete"
    );

    loop {
        let next = tokio::select! {
            biased;
            () = stop.cancelled() => {
                tracing::debug!(%session_id, "send-prompt reader: closed by the dispatch loop");
                break;
            }
            next = tokio::time::timeout(
                PROMPT_SOCKET_IO_TIMEOUT,
                TaskManagerMessage::read_from(&mut stream),
            ) => next,
        };
        match next {
            Ok(Ok(TaskManagerMessage::SendPromptOperation(operation))) => {
                let operation_id = match String::from_utf8(operation.operation_id) {
                    Ok(id) if !id.is_empty() => id,
                    _ => {
                        tracing::warn!(%session_id, "discarding prompt with invalid operation id");
                        break;
                    }
                };
                let prompt = operation.prompt;
                let outcome = match replay_cache.classify(&operation_id, &prompt) {
                    PromptOperationReplay::Completed(outcome) => outcome,
                    PromptOperationReplay::PayloadConflict => {
                        PromptWriteOutcome::Ambiguous(format!(
                            "stable operation {operation_id} was replayed with a different prompt"
                        ))
                    }
                    PromptOperationReplay::Fresh => match std::str::from_utf8(&prompt) {
                        Ok(text) => {
                            let text = text.to_string();
                            tracing::info!(
                                session_id = %session_id,
                                operation_id = %operation_id,
                                prompt_len = text.len(),
                                "received stable prompt operation; dispatching to ACP session"
                            );
                            let (completed, completion) = tokio::sync::oneshot::channel();
                            let queued = tokio::time::timeout(
                                PROMPT_SOCKET_QUEUE_TIMEOUT,
                                prompt_tx.send(SocketPrompt {
                                    operation_id: operation_id.clone(),
                                    text,
                                    completed,
                                }),
                            )
                            .await;
                            let outcome = match queued {
                                Ok(Ok(())) => match tokio::time::timeout(
                                    ACP_PROMPT_DISPATCH_TIMEOUT + Duration::from_secs(1),
                                    completion,
                                )
                                .await
                                {
                                    Ok(Ok(Ok(()))) => PromptWriteOutcome::Accepted,
                                    Ok(Ok(Err(error))) => PromptWriteOutcome::Ambiguous(error),
                                    Ok(Err(_)) => PromptWriteOutcome::Ambiguous(
                                        "ACP dispatch loop closed before acknowledgement"
                                            .to_string(),
                                    ),
                                    Err(_) => PromptWriteOutcome::Ambiguous(
                                        "ACP dispatch completion timed out".to_string(),
                                    ),
                                },
                                Ok(Err(_)) => PromptWriteOutcome::ExplicitlyRejected(
                                    "ACP dispatch queue closed before enqueue".to_string(),
                                ),
                                Err(_) => PromptWriteOutcome::ExplicitlyRejected(
                                    "ACP dispatch queue backpressure timed out before enqueue"
                                        .to_string(),
                                ),
                            };
                            replay_cache.record(&operation_id, &prompt, &outcome);
                            outcome
                        }
                        Err(e) => {
                            tracing::warn!(
                                session_id = %session_id,
                                error = %e,
                                "Discarding prompt operation with non-UTF-8 bytes"
                            );
                            break;
                        }
                    },
                };
                let (ack_status, ack_detail) = outcome.acknowledgement_fields();
                let ack = TaskManagerMessage::PromptDeliveryAck(PromptDeliveryAckPayload {
                    operation_id: operation_id.into_bytes(),
                    accepted: ack_status,
                    detail: ack_detail,
                });
                if !matches!(
                    tokio::time::timeout(PROMPT_SOCKET_IO_TIMEOUT, ack.write_to(&mut stream)).await,
                    Ok(Ok(()))
                ) {
                    tracing::debug!(%session_id, "send-prompt reader: acknowledgement write failed");
                    break;
                }
            }
            Ok(Ok(TaskManagerMessage::SendPrompt(bytes))) => match String::from_utf8(bytes) {
                Ok(text) => {
                    let (completed, _completion) = tokio::sync::oneshot::channel();
                    if prompt_tx
                        .try_send(SocketPrompt {
                            operation_id: uuid::Uuid::new_v4().to_string(),
                            text,
                            completed,
                        })
                        .is_err()
                    {
                        tracing::debug!(
                            session_id = %session_id,
                            "legacy prompt queue unavailable; exiting"
                        );
                        break;
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %e,
                        "Discarding SendPrompt with non-UTF-8 bytes"
                    );
                }
            },
            Ok(Ok(_)) => {
                // Other variants are not relevant to this reader; ignore.
            }
            Ok(Err(e)) => {
                if e.kind() != std::io::ErrorKind::UnexpectedEof {
                    tracing::debug!(
                        session_id = %session_id,
                        error = %e,
                        "send-prompt reader: socket read failed; exiting"
                    );
                }
                break;
            }
            Err(_) => {
                tracing::debug!(%session_id, "send-prompt reader: frame read timed out");
                break;
            }
        }
    }
}

/// Wait for the currently advertised reverse prompt source to end. Keeping
/// this as an explicit future lets the main ACP loop revoke its follow-up
/// policy immediately instead of retaining a dead source until process exit.
async fn wait_for_prompt_socket_reader_exit(
    reader: &mut Option<tokio::task::JoinHandle<()>>,
) -> Result<(), tokio::task::JoinError> {
    match reader.as_mut() {
        Some(reader) => reader.await,
        None => std::future::pending().await,
    }
}

/// How long closing the reverse prompt source waits for an acknowledgement
/// already in flight before it gives up and aborts the reader.
const PROMPT_SOCKET_READER_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Close the reverse prompt source: stop reading new prompt operations, let
/// the reader acknowledge the ones it already took, then end it.
///
/// Aborting the reader instead lost acknowledgements: a turn that fails
/// straight after its prompt is dispatched ends the dispatch loop, which used
/// to abort the reader in the window between the dispatch completing and its
/// `PromptDeliveryAck` being written, so the sender read an early EOF and
/// reported a delivered prompt as `delivery_uncertain`. Dropping
/// `socket_prompt_rx` first resolves any operation still queued and never
/// dispatched to an ambiguous acknowledgement instead of a wait for the
/// dispatch timeout. A reader that does not end within
/// [`PROMPT_SOCKET_READER_CLOSE_TIMEOUT`] is aborted.
async fn close_prompt_socket_reader(
    reader: Option<tokio::task::JoinHandle<()>>,
    stop: &tokio_util::sync::CancellationToken,
    socket_prompt_rx: tokio::sync::mpsc::Receiver<SocketPrompt>,
) {
    stop.cancel();
    drop(socket_prompt_rx);
    let Some(mut reader) = reader else {
        return;
    };
    match tokio::time::timeout(PROMPT_SOCKET_READER_CLOSE_TIMEOUT, &mut reader).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            if !error.is_cancelled() {
                tracing::warn!(%error, "Structured-prompt socket reader task failed");
            }
        }
        Err(_) => {
            tracing::warn!("Structured-prompt socket reader did not close in time; aborting it");
            reader.abort();
            let _ = reader.await;
        }
    }
}

/// Return the reverse-channel socket only when this launcher can consume
/// follow-up turns. A launch bounded to one turn (see [`bounded_to_one_turn`])
/// deliberately stops after its first terminal status, so advertising a
/// subscriber for it would make a queued frame look delivered even though the
/// dispatch loop cannot consume it. An empty start is not bounded to one turn,
/// and this channel is the only way its first turn can arrive.
fn structured_prompt_socket_path(
    task_manager_socket: Option<&Path>,
    one_turn: bool,
) -> Option<String> {
    if one_turn {
        None
    } else {
        task_manager_socket.map(|path| path.to_string_lossy().into_owned())
    }
}

/// Bound the second-stage ACP stdio write after a reverse-channel frame has
/// arrived. A wedged agent must cause this launcher to close its readiness
/// lease instead of leaving the dispatch loop blocked indefinitely.
async fn await_structured_prompt_dispatch<F>(dispatch: F) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    tokio::time::timeout(ACP_PROMPT_DISPATCH_TIMEOUT, dispatch).await.map_err(|_| {
        anyhow::anyhow!(
            "ACP prompt dispatch timed out after {} seconds",
            ACP_PROMPT_DISPATCH_TIMEOUT.as_secs()
        )
    })?
}

/// Find the command trace shim for development builds AND production installations.
///
/// This unified function works in all contexts:
/// - Development: cargo run from target/debug or target/release
/// - Testing: cargo test (Justfile pre-builds shim)
/// - Production: installed binaries with shim in standard locations
///
/// Search order:
/// 1. AH_COMMAND_TRACE_SHIM environment variable (explicit override)
/// 2. The shim already loaded into this process
///    ([`ah_command_trace_proto::shim_artifact::loaded_in_process`])
/// 3. Development build detection (if exe in target/debug or target/release)
/// 4. Production installation (same dir as exe, then system lib paths)
///
/// Returns None if the shim is not found (graceful fallback, no build invocation).
fn find_installed_shim() -> Option<PathBuf> {
    // The artifact name and the `deps/`-hash-tolerant matching rule live in
    // `ah_command_trace_proto::shim_artifact`, shared with the CLI launcher, the
    // PTY agent runner and `llm-api-proxy`. The three `cfg` ladders this replaced
    // all fell back to `libah_command_trace_shim.so` on Windows, which Cargo never
    // produces there (a PE cdylib is `ah_command_trace_shim.dll`, no `lib`
    // prefix), so the shim was undiscoverable on Windows.
    // `canonical_file_name()` builds the platform-correct artifact name at run
    // time (`std::env::consts::DLL_PREFIX`/`DLL_SUFFIX`), so it returns a
    // `String` and cannot initialize a `const`. A `let` binding is the fix; the
    // two `join` sites below take it by reference.
    let shim_name = ah_command_trace_proto::shim_artifact::canonical_file_name();

    // 1. Check environment variable override (works in all contexts)
    if let Ok(path) = std::env::var("AH_COMMAND_TRACE_SHIM") {
        let shim_path = PathBuf::from(path);
        if shim_path.exists() {
            tracing::debug!(path = %shim_path.display(), "Found shim via AH_COMMAND_TRACE_SHIM");
            return Some(shim_path);
        }
        tracing::warn!(
            path = %shim_path.display(),
            "AH_COMMAND_TRACE_SHIM set but file not found"
        );
    }

    // 2. The shim this process already runs under. The agent is given the
    //    same file, so this process's shim, which propagates itself onto the
    //    agent's spawn, adds nothing and the agent loads one copy.
    if let Some(loaded) = ah_command_trace_proto::shim_artifact::loaded_in_process() {
        tracing::debug!(path = %loaded.display(), "Using the shim loaded into this process");
        return Some(loaded);
    }

    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!(error = %e, "Could not determine current executable path");
            return None;
        }
    };

    let exe_dir = match exe_path.parent() {
        Some(d) => d,
        None => {
            tracing::debug!("Could not determine executable directory");
            return None;
        }
    };

    // 2. Development build detection: check if exe is in target/debug or target/release
    let exe_dir_name = exe_dir.file_name().and_then(|n| n.to_str());
    let is_dev_build = matches!(exe_dir_name, Some("debug") | Some("release"));

    if is_dev_build {
        // In development, shim is in ./deps/ subdirectory
        let deps_dir = exe_dir.join("deps");
        // Matches cargo's `-<hash>` suffixed copies while rejecting the sibling
        // `.rmeta`/`.lib`/`.pdb` artifacts — feeding a non-loadable file to
        // DYLD_INSERT_LIBRARIES makes the child exit 1.
        if let Some(path) = ah_command_trace_proto::shim_artifact::find_in_dir(&deps_dir) {
            tracing::debug!(
                path = %path.display(),
                "Found shim in development build deps/"
            );
            return Some(path);
        }
        tracing::debug!(
            deps_dir = %deps_dir.display(),
            "Development build detected but shim not found in deps/ - run 'cargo build -p ah-command-trace-shim'"
        );
    }

    // 3. Production installation: check alongside executable
    let shim_path = exe_dir.join(&shim_name);
    if shim_path.exists() {
        tracing::debug!(path = %shim_path.display(), "Found shim alongside executable");
        return Some(shim_path);
    }

    // 4. Check standard system library paths (production only)
    #[cfg(target_os = "linux")]
    let lib_dirs = vec![
        PathBuf::from("/usr/lib"),
        PathBuf::from("/usr/local/lib"),
        PathBuf::from("/usr/lib/x86_64-linux-gnu"),
    ];
    #[cfg(target_os = "macos")]
    let lib_dirs = vec![
        PathBuf::from("/usr/local/lib"),
        PathBuf::from("/opt/homebrew/lib"),
    ];
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let lib_dirs: Vec<PathBuf> = vec![];

    for dir in lib_dirs {
        let shim_path = dir.join(&shim_name);
        if shim_path.exists() {
            tracing::debug!(path = %shim_path.display(), "Found shim in system library path");
            return Some(shim_path);
        }
    }

    tracing::debug!(
        exe_dir = %exe_dir.display(),
        "Command trace shim not found - command tracing will be disabled"
    );
    None
}

/// Set up command tracing infrastructure if task_manager_socket is configured.
///
/// Returns (bridge, env_vars, event_rx, temp_dir):
/// - bridge: CommandTraceBridge instance (or None if shim not found)
/// - env_vars: Environment variables to pass to agent (LD_PRELOAD, etc.)
/// - event_rx: Receiver for command trace events (or None if no bridge)
/// - temp_dir: Temporary directory for socket (kept alive for bridge lifetime)
///
/// The shim is not injected into an agent that cannot run with it — an image
/// dyld would terminate for it (`ah_agents::recorded_image_blocker`: an
/// `arm64e` image the kernel runs with pointer authentication enabled, such as
/// the `/usr/bin/env` of a `#!/usr/bin/env …` script; a Node.js single
/// executable application) or an agent known not to run with it loaded
/// (`ah_agents::agent_shim_incompatibility`): the agent's commands are then not
/// traced, which is said, rather than the agent killed at launch.
///
/// The bridge relays every notification to the command-trace endpoint this
/// client was itself given (`AH_CMDTRACE_SOCKET`: the recorder hosting the
/// session, whose bridge runs the session's live Anti-Halting Monitor), so the
/// agent's commands reach that monitor although the agent reports here.
///
/// An agent launched as a protected macOS system binary (`/bin/sh -c 'exec
/// "$0" "$@"' agent`, as distribution wrappers start agents) is started as
/// that binary's drop-in replacement, which takes the shim
/// (`ah_agents::sip_replacement_launch`): the fifth value is the executable
/// to start in place of `acp_command.binary` when the shim is injected.
async fn setup_command_tracing(
    acp_command: &AcpLaunchCommand,
) -> anyhow::Result<(
    Option<CommandTraceBridge>,
    Vec<(String, String)>,
    Option<tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent>>,
    Option<TempDir>,
    Option<PathBuf>,
)> {
    let binary = acp_command.binary.to_string_lossy();
    let replacement = ah_agents::sip_replacement_launch(&binary, None);
    let launched = replacement.as_deref().unwrap_or(&binary);
    if let Some(reason) = ah_agents::recorded_image_blocker(launched)
        .or_else(|| ah_agents::agent_shim_incompatibility(&binary, &acp_command.args, None))
    {
        tracing::warn!(
            agent = %binary,
            "Not injecting the command-trace shim into the ACP agent, so its commands are not \
             traced (and no stalled command of it will be detected): {reason}"
        );
        return Ok((None, Vec::new(), None, None, None));
    }

    // Find shim library
    let shim_path = match find_installed_shim() {
        Some(path) => path,
        None => {
            tracing::debug!("Command trace shim not found, command tracing disabled");
            return Ok((None, Vec::new(), None, None, None));
        }
    };
    if let Some(replacement) = &replacement {
        tracing::info!(
            agent = %binary,
            replacement = %replacement,
            "Starting the ACP agent's protected system binary as its drop-in replacement, which \
             takes the command-trace shim"
        );
    }

    // Create temp directory for socket
    let temp_dir =
        TempDir::new().context("Failed to create temp directory for command trace socket")?;
    let socket_path = temp_dir.path().join("cmdtrace.sock");

    // Create broadcast channel for events
    let (event_tx, event_rx) = tokio::sync::broadcast::channel(1024);

    // Start CommandTraceBridge
    // Traced without the Anti-Halting Monitor: the ACP client's own bridge
    // forwards the ACP agent's command events to the task manager, and the
    // session's live monitor runs in the recorder hosting this client — so
    // every notification is relayed there too.
    let mut config = CommandTraceBridgeConfig::new(socket_path.clone());
    if let Some(upstream) = std::env::var_os("AH_CMDTRACE_SOCKET").filter(|value| !value.is_empty())
    {
        config = config.with_upstream(PathBuf::from(upstream));
    }
    let bridge = CommandTraceBridge::start(config, event_tx).await?;

    // Get shim environment variables
    let shim_vars = shim_environment_vars(&socket_path, &shim_path);

    tracing::info!(
        socket_path = %socket_path.display(),
        shim_path = %shim_path.display(),
        "Command tracing enabled"
    );

    Ok((
        Some(bridge),
        shim_vars,
        Some(event_rx),
        Some(temp_dir),
        replacement.map(PathBuf::from),
    ))
}

/// Spawn a forwarder task that forwards CommandTrace events to the daemon.
///
/// Routes through the M9 `DaemonSessionClient` for reconnect-with-resume,
/// matching the pattern established by `spawn_task_event_forwarder` (M13a).
fn spawn_command_trace_forwarder(
    event_rx: tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent>,
    session_id: String,
    direct_event_sender: Option<tokio::sync::mpsc::UnboundedSender<CoreSessionEvent>>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let direct_env = std::env::var("AH_TASK_MANAGER_DIRECT_SOCKET").ok();
    let prefer_direct = direct_task_manager_requested(direct_env.as_deref());
    spawn_command_trace_forwarder_for_mode(event_rx, session_id, direct_event_sender, prefer_direct)
}

fn spawn_command_trace_forwarder_for_mode(
    event_rx: tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent>,
    session_id: String,
    direct_event_sender: Option<tokio::sync::mpsc::UnboundedSender<CoreSessionEvent>>,
    prefer_direct: bool,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    if prefer_direct {
        let sender = direct_event_sender.with_context(|| {
            format!(
                "direct command-trace forwarding for session {session_id} requires an active task-event socket"
            )
        })?;
        return Ok(spawn_command_trace_forwarder_with_event_sender(
            sender, event_rx, session_id,
        ));
    }

    let client = open_daemon_route_client(&session_id, daemon_route_options());
    Ok(spawn_command_trace_forwarder_with_client(
        client, event_rx, session_id,
    ))
}

fn direct_task_manager_requested(value: Option<&str>) -> bool {
    value.is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

/// Forward command-trace events through the task-event forwarder's existing
/// direct socket connection. This preserves the harness-owned socket contract
/// without opening a daemon client or registering a second primary recorder for
/// the same session.
fn spawn_command_trace_forwarder_with_event_sender(
    event_sender: tokio::sync::mpsc::UnboundedSender<CoreSessionEvent>,
    mut event_rx: tokio::sync::broadcast::Receiver<CoreSessionEvent>,
    session_id: String,
) -> tokio::task::JoinHandle<()> {
    tracing::debug!(
        session_id = %session_id,
        "command-trace forwarder: routing through direct task-event socket"
    );
    tokio::spawn(async move {
        loop {
            match event_rx.recv().await {
                Ok(event) => {
                    if event_sender.send(event).is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(
                        skipped = n,
                        "command-trace forwarder lagged; dropping frames"
                    );
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        tracing::debug!("Direct command trace forwarder ended");
    })
}

/// Drive `DaemonSessionClient` from a broadcast stream of `SessionEvent`s.
/// Caller-injected client lets tests substitute an in-process daemon.
fn spawn_command_trace_forwarder_with_client(
    mut client: ah_server::recorder::DaemonSessionClient,
    mut event_rx: tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent>,
    session_id: String,
) -> tokio::task::JoinHandle<()> {
    tracing::debug!(
        session_id = %session_id,
        "command-trace forwarder: routing through DaemonSessionClient"
    );
    let mut account_handoff =
        ah_server::producer_account_handoff::ProducerAccountHandoff::from_environment(&session_id);
    tokio::spawn(async move {
        loop {
            match event_rx.recv().await {
                Ok(core_event) => {
                    if let Some(session_event) =
                        task_event_to_session_event(&session_id, &core_event)
                    {
                        if let Err(err) = client
                            .send_with_account_handoff(&mut account_handoff, session_event)
                            .await
                        {
                            tracing::warn!(
                                error = %err,
                                "DaemonSessionClient::send failed (command trace forwarder)"
                            );
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(
                        skipped = n,
                        "command-trace forwarder lagged; dropping frames"
                    );
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break;
                }
            }
        }
        if let Err(err) = client.close().await {
            tracing::debug!(error = %err, "DaemonSessionClient::close errored (command trace)");
        }
        tracing::debug!("Command trace forwarder ended");
    })
}

/// Run an ACP client session and replay the collected activity in the TUI.
pub async fn run_acp_client(config: AcpClientConfig) -> anyhow::Result<()> {
    // Avoid job-control stop signals when running in headless/test environments where the
    // process may not own the controlling TTY (e.g., `cargo test` with piped stdio).
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::signal(libc::SIGTTIN, libc::SIG_IGN);
    }

    // The agent leads a process group of its own, which none of the signals
    // that end this client reaches (the executor's retirement of the launch,
    // the recorder's termination of its PTY child, a hang-up). So a client
    // told to terminate retires the agent's group first: SIGTERM, a second's
    // grace, SIGKILL (`specs/REST-Service/API.md` § "Task-level Pause /
    // Resume / Stop"). Installed before the agent is spawned, so its startup
    // is covered too.
    if let Err(error) = ah_agents::agent_process_group::retire_agents_on_termination_signals() {
        tracing::warn!(
            %error,
            "Could not install ACP agent retirement on termination signals"
        );
    }

    if config.stdio_bridge {
        return run_stdio_bridge(&config).await;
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
    let (socket_prompt_tx, mut socket_prompt_rx) =
        tokio::sync::mpsc::channel::<SocketPrompt>(PROMPT_SOCKET_QUEUE_CAPACITY);

    // Extract config values early so we can use them for child process setup.
    let is_non_interactive = config.non_interactive;
    // Every decision about *follow-up turns* reads this, not the flag: see
    // `bounded_to_one_turn` for why an empty start is not one turn.
    let one_turn = bounded_to_one_turn(is_non_interactive, config.prompt.is_some());
    let output_format = config.output_format;

    // Determine if we should run the TUI viewer based on output format:
    // - Text format with terminal → Show TUI
    // - Json/StreamJson/BasicText → No TUI, output only
    // - Non-terminal or recorder environment → No TUI
    let uses_tui_format = matches!(output_format, ah_domain_types::OutputFormat::Text);
    let run_viewer = uses_tui_format
        && std::io::stdout().is_terminal()
        && config.task_manager_socket.is_none()
        && std::env::var("AH_RECORDER_IPC_SOCKET").is_err();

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
                scrollback: ah_recorder::LIVE_SCROLLBACK_LINES,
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
                Some(prompt_tx.clone())
            } else {
                None
            },
            show_task_entry,
            shutdown_tx: Some(shutdown_tx),
            // M4 sudo approval bridge is wired by the launch path when the
            // broker is armed (M3 `ArmedBroker`); the ACP replay/viewer path
            // does not arm a broker, so no registry is provided here.
            sudo_registry: None,
            // EG1 egress (domain) approval bridge is wired by the launch path
            // when the egress broker is armed; the ACP replay/viewer path does
            // not arm a broker, so no registry is provided here (mirrors sudo).
            domain_registry: None,
            // The ACP interactive path is structured-only (no recorded PTY
            // stream): nothing ever feeds the native SessionViewer, so it would be
            // permanently empty. Passing `None` here therefore also suppresses the
            // runtime switch affordance + toggle (derived as
            // `native_terminal_seed.is_some()` in the loop), so the user can never
            // land on that empty native view.
            native_terminal_seed: None,
            initial_active: crate::switchable::ActiveUi::Activity,
            // The ACP interactive path has no workspace-scanned link spans.
            terminal_link_spans: Vec::new(),
            workspace_root: None,
            // The ACP interactive path is a local session with no REST server,
            // so the Share popup degrades gracefully (M12): it opens and drives
            // its view model, but there is no live mint/list/revoke seam here.
            session_share_api: None,
            // The ACP interactive path has no bound REST session id for the
            // Share popup here (local session); the popup no-ops on open.
            session_id: None,
            // The ACP interactive path does not thread a resolved agent display
            // name here; the Activity footer switch affordance falls back to
            // "Switch to Native TUI".
            agent_display_name: None,
            // The ACP interactive path is not attached to an in-process follower
            // (no live remote PTY stream, no keystroke forwarding).
            live_pty_rx: None,
            keystroke_tx: None,
            // Structured-only ACP session: no native view, so the footer's
            // right slot shows a passive ` <Agent> (ACP) ` label identifying the
            // bridged ACP agent (derived from the launch-command binary) instead
            // of a switch affordance.
            acp_agent_name: Some(acp_agent_label_name(&config.acp_command)),
            // The ACP interactive path folds its structured stream through the
            // ACP client's own channel, not the shared-session-join seam.
            live_session_event_rx: None,
            shared_view_banner: None,
        })
    } else {
        None
    };

    // Set up command tracing if task_manager_socket is configured
    let (command_trace_bridge, shim_env_vars, event_rx, _trace_temp_dir, sip_replacement) =
        if config.task_manager_socket.is_some() {
            setup_command_tracing(&config.acp_command).await?
        } else {
            (None, Vec::new(), None, None, None)
        };
    // The agent's launch command, with a protected system binary replaced by
    // the drop-in the shim was set up for (`setup_command_tracing`).
    let mut agent_command = config.acp_command.clone();
    if let Some(replacement) = sip_replacement {
        agent_command.binary = replacement;
    }

    let agent_env_vars =
        agent_env_vars_with_session_home(shim_env_vars, config.session_home.as_deref());
    tracing::debug!(
        has_cmdtrace_passthrough = agent_env_vars
            .iter()
            .any(|(key, value)| key == "AH_CMDTRACE_PASSTHROUGH" && !value.is_empty()),
        has_cmdtrace_session_socket = agent_env_vars
            .iter()
            .any(|(key, value)| key == "AH_CMDTRACE_SESSION_SOCKET" && !value.is_empty()),
        has_cmdtrace_ah_path = agent_env_vars
            .iter()
            .any(|(key, value)| key == "AH_CMDTRACE_AH_PATH" && !value.is_empty()),
        has_remote_command_exec_socket = agent_env_vars
            .iter()
            .any(|(key, value)| key == "AH_REMOTE_COMMAND_EXEC_SOCKET" && !value.is_empty()),
        "Prepared ACP agent command-trace environment"
    );
    if let Some(session_home) = &config.session_home {
        tracing::debug!(
            session_home = %session_home.display(),
            "Setting HOME for ACP agent (session-specific credentials)"
        );
    }

    // Create TuiSessionConfig from AcpClientConfig
    let cwd = std::env::current_dir()?;
    tracing::debug!("ACP client workspace_dir (from current_dir): {:?}", cwd);
    let session_config = ah_agents::tui_session::TuiSessionConfig::builder()
        .agent_command(agent_command)
        .workspace_dir(cwd.clone())
        .pty_cols(120)
        .pty_rows(40)
        .agent_env_vars(agent_env_vars)
        .build();

    // Create session ID
    let session_id = new_tui_acp_session_id();
    let socket_session_id = std::env::var("AH_SESSION_ID").unwrap_or_else(|_| session_id.clone());

    // Complete every fallible recorder/trace forwarding setup before starting
    // the ACP child. A setup error can then return without revoking a prompt
    // lease or cleaning up a live session.
    let socket_forwarder = if let Some(socket_path) = &config.task_manager_socket {
        spawn_task_event_forwarder(
            socket_path.to_string_lossy().to_string(),
            socket_session_id.clone(),
        )
        .await?
    } else {
        None
    };
    let command_trace_forwarder =
        if let (Some(event_rx), Some(_)) = (event_rx, &config.task_manager_socket) {
            Some(spawn_command_trace_forwarder(
                event_rx,
                socket_session_id.clone(),
                socket_forwarder.clone(),
            )?)
        } else {
            None
        };

    // Create TuiAcpSession
    let mut session = ah_agents::TuiAcpSession::new(session_id.clone(), session_config)?;
    // Until a reverse channel completes its typed handshake, only a real
    // viewer counts as a follow-up source. This conservative initial policy
    // prevents a configured but unavailable task-manager socket from leaving
    // a headless ACP child alive after EndTurn.
    session.set_terminate_after_turn(terminate_after_first_turn(one_turn, run_viewer, false));

    tracing::debug!("Starting TuiAcpSession");
    if let Err(error) = start_session_and_configure_model(&mut session, &config).await {
        if let Some(tx) = &socket_forwarder {
            let _ = tx.send(CoreSessionEvent::Log {
                level: LogLevel::Error,
                message: format!("{error:#}"),
                tool_execution_id: None,
                ts: chrono::Utc::now(),
            });
            let _ = tx.send(CoreSessionEvent::Status {
                status: TaskState::Failed,
                ts: chrono::Utc::now(),
            });
        }
        let stop_result = session.stop().await;
        if let Some(bridge) = command_trace_bridge {
            bridge.shutdown().await;
        }
        if let Some(forwarder) = command_trace_forwarder {
            let _ = forwarder.await;
        }
        return match stop_result {
            Ok(()) => Err(error),
            Err(stop_error) => Err(error.context(format!(
                "stopping ACP session after startup failure also failed: {stop_error}"
            ))),
        };
    }

    // Establish readiness before sending the first prompt. Registration is
    // what changes a headless launch from one-shot to repromptable, and must be
    // known before the agent can publish its first EndTurn.
    let prompt_socket_stop = tokio_util::sync::CancellationToken::new();
    let mut prompt_socket_reader = if let Some(socket_path) =
        structured_prompt_socket_path(config.task_manager_socket.as_deref(), one_turn)
    {
        match connect_send_prompt_socket(&socket_path, &socket_session_id).await {
            Ok(stream) => {
                let session_id = socket_session_id.clone();
                let replay_cache =
                    ah_core::structured_prompt::PromptOperationReplayCache::default();
                let stop = prompt_socket_stop.clone();
                Some(tokio::spawn(async move {
                    run_send_prompt_socket_reader(
                        stream,
                        session_id,
                        socket_prompt_tx,
                        replay_cache,
                        stop,
                    )
                    .await;
                }))
            }
            Err(error) => {
                tracing::warn!(
                    socket = %socket_path,
                    session_id = %socket_session_id,
                    %error,
                    "Structured-prompt source unavailable; retaining one-shot lifecycle"
                );
                None
            }
        }
    } else {
        None
    };
    session.set_terminate_after_turn(terminate_after_first_turn(
        one_turn,
        run_viewer,
        prompt_socket_reader.is_some(),
    ));
    // The turn-control link: an interrupt of the session's turn arrives here
    // and becomes the agent's `session/cancel`. Without a task manager there
    // is nothing to interrupt from, and the session runs as before.
    let (interrupt_tx, mut interrupt_rx) = tokio::sync::mpsc::unbounded_channel::<TurnControl>();
    let turn_control_reader = match config.task_manager_socket.as_deref() {
        Some(socket) => match connect_turn_control(socket, &socket_session_id).await {
            Ok(stream) => {
                // With a link to take a person's answer over, the agent's
                // permission requests are held as questions rather than
                // approved by this client.
                session.set_hold_permission_requests(true);
                Some(tokio::spawn(run_turn_control_reader(stream, interrupt_tx)))
            }
            Err(error) => {
                tracing::warn!(
                    socket = %socket.display(),
                    session_id = %socket_session_id,
                    %error,
                    "turn-control link unavailable; the session's turns cannot be interrupted"
                );
                // The session's record says so too: without the link this
                // client approves the agent's permission requests itself.
                if let Some(tx) = &socket_forwarder {
                    let _ = tx.send(CoreSessionEvent::Log {
                        level: LogLevel::Warn,
                        message: format!(
                            "turn-control link unavailable ({error:#}): permission requests \
                             are approved by the ACP client and the turn cannot be interrupted"
                        ),
                        tool_execution_id: None,
                        ts: chrono::Utc::now(),
                    });
                }
                None
            }
        },
        None => None,
    };
    let mut interrupt_pending = false;
    if let Err(error) = send_initial_prompt(&mut session, &config, is_non_interactive).await {
        if let Some(reader) = turn_control_reader.as_ref() {
            reader.abort();
        }
        close_prompt_socket_reader(
            prompt_socket_reader.take(),
            &prompt_socket_stop,
            socket_prompt_rx,
        )
        .await;
        let stop_result = session.stop().await;
        if let Some(bridge) = command_trace_bridge {
            bridge.shutdown().await;
        }
        if let Some(forwarder) = command_trace_forwarder {
            let _ = forwarder.await;
        }
        return match stop_result {
            Ok(()) => Err(error),
            Err(stop_error) => Err(error.context(format!(
                "stopping ACP session after initial prompt failure also failed: {stop_error}"
            ))),
        };
    }

    // Tool registry for correlating ToolUse/ToolResult events
    let mut tool_registry = HashMap::<String, AgentActivityRow>::new();

    // Open a side-channel to the task-manager socket purely to receive
    // stable prompt-operation frames. This unblocks mid-session prompt injection from
    // tools like `LocalTaskHarness::send_prompt` and the daemon's
    // `TaskManager::send_prompt` RPC: the task manager writes
    // `TaskManagerMessage::SendPromptOperation` to the dedicated prompt subscribers
    // registered for the session, and this side-channel reads it and feeds the launcher's
    // existing `prompt_tx` channel. Outbound prompts share a single tokio
    // mpsc with TUI prompts so the dispatch loop below treats both
    // identically.
    // Start the viewer only after the session, advertised reverse prompt
    // source, and every fallible forwarding setup step are ready. Early
    // startup failures therefore cannot detach a blocking UI thread or leave
    // the global TUI-active flag set.
    if run_viewer {
        TUI_ACTIVE.store(true, Ordering::Relaxed);
    }
    let tui_thread_handle = if let Some(params) = tui_params {
        tracing::debug!("Spawning TUI session viewer on separate thread");
        Some(std::thread::spawn(move || {
            let result = run_agent_activity_on_thread(params);
            if let Err(err) = result {
                tracing::warn!(error = %err, "Agent session viewer exited with error");
            }
            TUI_ACTIVE.store(false, Ordering::Relaxed);
        }))
    } else {
        None
    };

    // Writer for basic-text mode that handles streaming output
    let mut basic_text_writer = BasicTextWriter::new();
    let mut final_status = None;
    let mut provider_error = CausalError::default();
    let mut prompt_dispatch_error = None;

    // Event processing loop
    // This loop handles:
    // 1. Polling events from TuiAcpSession
    // 2. Translating CoreSessionEvent to AgentActivityRow
    // 3. Forwarding events based on output format
    // 4. Handling interactive mode prompt forwarding
    loop {
        tokio::select! {
            prompt_reader_result = wait_for_prompt_socket_reader_exit(&mut prompt_socket_reader),
                if prompt_socket_reader.is_some() => {
                // A reverse socket is a live readiness lease, not a permanent
                // launch attribute. Once it ends, a headless client has no
                // source of another turn and must stop instead of lingering
                // forever after EndTurn. A real viewer remains repromptable.
                prompt_socket_reader.take();
                if let Err(error) = prompt_reader_result {
                    tracing::warn!(%error, "Structured-prompt socket reader task failed");
                } else {
                    tracing::debug!("Structured-prompt socket reader ended");
                }
                session.set_terminate_after_turn(terminate_after_first_turn(
                    one_turn,
                    run_viewer,
                    false,
                ));
                if !run_viewer {
                    break;
                }
            }

            // Wait for events from the session
            has_events = session.wait_for_events() => {
                if !has_events {
                    tracing::debug!("Session ended (wait_for_events returned false)");
                    break;
                }

                // Poll all available events
                while let Some(event) = session.poll_event() {
                    let event = if interrupt_pending {
                        let (event, ended) = interrupted_turn_end(event);
                        if ended {
                            interrupt_pending = false;
                        }
                        event
                    } else {
                        event
                    };
                    provider_error.observe(&event);
                    // Forward to task manager socket if recording
                    if let Some(tx) = socket_forwarder.as_ref() {
                        let _ = tx.send(event.clone());
                    }

                    // Translate CoreSessionEvent to AgentActivityRow and emit to TUI
                    if let Some(row) = task_event_to_activity_row(&event, &mut tool_registry) {
                        let _ = activity_tx.send(row);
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
                                CoreSessionEvent::Thought { thought, .. } => {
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

                    if final_status.is_none() {
                        final_status = client_final_status(&event, one_turn);
                    }
                }

                if let Some(status) = final_status {
                    tracing::debug!(
                        status = %status,
                        "Non-interactive mode: turn reached final status, exiting"
                    );
                    break;
                }
            }

            // Handle TUI prompt forwarding (interactive mode only)
            Some(prompt_text) = prompt_rx.recv(), if !is_non_interactive => {
                tracing::debug!(
                    prompt_len = prompt_text.len(),
                    prompt_preview = %prompt_text.chars().take(50).collect::<String>(),
                    "Forwarding TUI prompt to ACP agent"
                );
                if let Err(error) =
                    await_structured_prompt_dispatch(session.send_prompt(&prompt_text)).await
                {
                    tracing::warn!(%error, "Failed to send structured ACP prompt; revoking subscriber");
                    prompt_dispatch_error = Some(error);
                    break;
                }
            }

            // An interrupt of the turn (the daemon's `InterruptTurn`): the
            // agent is sent `session/cancel`, and its answer ends the turn,
            // not the session (`interrupted_turn_end`).
            Some(control) = interrupt_rx.recv() => match control {
                TurnControl::Interrupt => match session.cancel_turn().await {
                    Ok(()) => interrupt_pending = true,
                    Err(error) => tracing::warn!(%error, "could not interrupt the agent's turn"),
                },
                TurnControl::Answer(answer) => match session.answer_held_permission(&answer).await {
                    Ok(true) => tracing::debug!("answered the agent's held permission request"),
                    Ok(false) => tracing::warn!(%answer, "no held permission request takes the answer"),
                    Err(error) => tracing::warn!(%error, "could not answer the agent's permission request"),
                },
            },

            Some(socket_prompt) = socket_prompt_rx.recv(), if !one_turn => {
                tracing::debug!(
                    operation_id = %socket_prompt.operation_id,
                    prompt_len = socket_prompt.text.len(),
                    "forwarding durable socket prompt to ACP agent"
                );
                let result = await_structured_prompt_dispatch(
                    session.send_prompt(&socket_prompt.text)
                ).await.map_err(|error| error.to_string());
                let failed = result.as_ref().err().cloned();
                let _ = socket_prompt.completed.send(result);
                if let Some(error) = failed {
                    tracing::warn!(%error, "failed to send structured ACP prompt; revoking subscriber");
                    prompt_dispatch_error = Some(anyhow::anyhow!(error));
                    break;
                }
            }

            // Check for TUI shutdown signal
            _ = async {
                loop {
                    if shutdown_rx.try_recv().is_ok() {
                        tracing::debug!("TUI shutdown signal received");
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }, if run_viewer => {
                tracing::debug!("TUI exited, shutting down ACP client");
                break;
            }
        }
    }

    // The reverse channel is a readiness lease. Close it as soon as this
    // dispatch loop stops accepting prompts; dropping a detached JoinHandle
    // would leave the socket registered long enough for a later prompt write
    // to be falsely acknowledged after the ACP session had ended. Closing
    // stops it reading new prompts but lets it acknowledge the one it just
    // dispatched (`close_prompt_socket_reader`).
    close_prompt_socket_reader(prompt_socket_reader, &prompt_socket_stop, socket_prompt_rx).await;
    // No turn is left to interrupt: the turn-control link closes with the loop.
    if let Some(reader) = turn_control_reader {
        reader.abort();
    }

    // Grace period: drain late-arriving events from background terminal monitoring tasks.
    // Terminal execution tasks (spawned during terminal/create interception) may emit
    // ToolResult events after the session loop exits but before the session is stopped.
    {
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
        while let Some(event) = session.poll_event() {
            if let Some(tx) = socket_forwarder.as_ref() {
                let _ = tx.send(event.clone());
            }
            if let Some(row) = task_event_to_activity_row(&event, &mut tool_registry) {
                let _ = activity_tx.send(row);
            }
        }
    }

    // Flush basic-text writer
    if matches!(output_format, ah_domain_types::OutputFormat::BasicText) {
        basic_text_writer.flush();
    }

    // The ACP turn-complete status is `Paused` so interactive clients can
    // reprompt. For non-interactive CLI/REST execution, publish the process
    // terminal status before shutting the child session down.
    if let Some(status) = final_status {
        let event = CoreSessionEvent::Status {
            status,
            ts: chrono::Utc::now(),
        };

        if let Some(tx) = socket_forwarder.as_ref() {
            let _ = tx.send(event.clone());
        }

        match output_format {
            ah_domain_types::OutputFormat::Json | ah_domain_types::OutputFormat::StreamJson => {
                if let Ok(line) = serde_json::to_string(&event) {
                    write_line_stdout(&line);
                }
            }
            ah_domain_types::OutputFormat::BasicText => {
                if let Some(line) = format_task_event_as_text(&event) {
                    basic_text_writer.write_event(&line);
                    basic_text_writer.flush();
                }
            }
            ah_domain_types::OutputFormat::Text => {
                if !TUI_ACTIVE.load(Ordering::Relaxed) {
                    if let Ok(line) = serde_json::to_string(&event) {
                        write_line_stdout(&line);
                    }
                }
            }
        }

        tokio::task::yield_now().await;
    }

    // Stop the session gracefully. Preserve a dispatch failure as the primary
    // error, but still run every cleanup step below before returning it.
    tracing::debug!("Stopping TuiAcpSession");
    let stop_result = session.stop().await;

    // Cleanup command trace bridge if it was started
    if let Some(bridge) = command_trace_bridge {
        tracing::debug!("Shutting down command trace bridge");
        bridge.shutdown().await;
    }
    if let Some(forwarder) = command_trace_forwarder {
        let _ = forwarder.await;
    }

    // Drop activity sender to close the stream
    drop(activity_tx);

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

    if let Some(error) = prompt_dispatch_error {
        if let Err(stop_error) = stop_result {
            return Err(error.context(format!(
                "stopping ACP session after prompt dispatch failure also failed: {stop_error}"
            )));
        }
        return Err(error);
    }
    stop_result?;
    if final_status == Some(TaskState::Failed) {
        anyhow::bail!(
            "{}",
            provider_error
                .into_message()
                .unwrap_or_else(|| "ACP agent turn failed".to_string())
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::task_manager_wire::TaskManagerMessage;
    use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
    use ah_server::client::EnsureDaemonOptions;
    use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};
    use ah_server::recorder::{DaemonSessionClient, RecordingAggregator};
    use chrono::Utc;
    use std::time::Duration;

    /// A failed run exits with the provider error that failed it, not with
    /// whatever was logged while the bridge shut down afterwards.
    #[test]
    fn failed_run_reports_the_error_that_failed_it() {
        let log = |message: &str| CoreSessionEvent::Log {
            level: LogLevel::Error,
            message: message.into(),
            tool_execution_id: None,
            ts: Utc::now(),
        };
        let failed = CoreSessionEvent::Status {
            status: TaskState::Failed,
            ts: Utc::now(),
        };
        let mut error = CausalError::default();
        for event in [
            log("You've hit your usage limit"),
            failed.clone(),
            log("bridge exited with status 1"),
            failed,
        ] {
            error.observe(&event);
        }
        assert_eq!(
            error.into_message().as_deref(),
            Some("You've hit your usage limit")
        );
    }

    struct FailureLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl FailureLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-tui-acp-client-{name}-{}-{}.log",
                std::process::id(),
                Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create ACP client test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            writeln!(self.file, "{message}").expect("write ACP client test log");
        }
    }

    impl Drop for FailureLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// The rule behind every follow-up decision: a non-interactive launch with
    /// its own task is one turn; one with no prompt is an empty start and is a
    /// conversation; an interactive launch is never bounded.
    #[test]
    fn an_empty_non_interactive_start_is_not_bounded_to_one_turn() {
        assert!(
            bounded_to_one_turn(true, true),
            "a prompted non-interactive launch is one turn"
        );
        assert!(
            !bounded_to_one_turn(true, false),
            "an empty start waits for `ah session prompt`, so it is not one turn"
        );
        assert!(!bounded_to_one_turn(false, true));
        assert!(!bounded_to_one_turn(false, false));
    }

    #[test]
    fn noninteractive_acp_client_does_not_advertise_structured_prompt() {
        let mut log = FailureLog::new("noninteractive-no-prompt-subscriber");
        let socket = Path::new("/tmp/task-manager.sock");
        let noninteractive = structured_prompt_socket_path(Some(socket), true);
        let interactive = structured_prompt_socket_path(Some(socket), false);
        log.record(format!(
            "noninteractive={noninteractive:?} interactive={interactive:?}"
        ));

        assert_eq!(noninteractive, None);
        assert_eq!(interactive.as_deref(), Some("/tmp/task-manager.sock"));
    }

    #[test]
    fn acp_client_terminates_only_when_no_follow_up_source() {
        let mut log = FailureLog::new("terminate-only-without-follow-up-source");
        let cases = [
            (true, false, false, true),
            (true, true, true, true),
            (false, false, false, true),
            (false, true, false, false),
            (false, false, true, false),
        ];

        for (non_interactive, viewer, structured_prompt, expected) in cases {
            let actual = terminate_after_first_turn(non_interactive, viewer, structured_prompt);
            log.record(format!(
                "non_interactive={non_interactive} viewer={viewer} structured_prompt={structured_prompt} actual={actual} expected={expected}"
            ));
            assert_eq!(actual, expected);
        }
    }

    #[tokio::test]
    async fn failed_prompt_registration_keeps_headless_client_one_shot() {
        let mut log = FailureLog::new("failed-prompt-registration-keeps-one-shot");
        let socket_dir = tempfile::tempdir().expect("prompt socket directory");
        let socket_path = socket_dir.path().join("task-manager.sock");
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)
            .expect("bind task-manager listener");
        let server = tokio::spawn(async move {
            let mut stream = listener.accept().await.expect("accept prompt subscriber");
            let registration = TaskManagerMessage::read_from(&mut stream)
                .await
                .expect("read prompt subscriber registration");
            assert!(matches!(
                registration,
                TaskManagerMessage::RegisterPromptSubscriber(_)
            ));
            // Closing without PromptSubscriberReady proves that a configured
            // socket is not itself a usable follow-up source.
        });

        let connected = connect_send_prompt_socket(
            &socket_path.to_string_lossy(),
            "headless-registration-failure",
        )
        .await;
        server.await.expect("registration server task");
        let terminate = terminate_after_first_turn(false, false, connected.is_ok());
        let connection_error = connected.as_ref().err().map(ToString::to_string);
        log.record(format!(
            "connection_error={connection_error:?} terminate_after_first_turn={terminate}"
        ));

        assert!(
            connected.is_err(),
            "missing readiness acknowledgement must fail"
        );
        assert!(
            terminate,
            "a failed reverse-channel handshake must not keep a headless ACP process alive"
        );
    }

    #[tokio::test]
    async fn ended_prompt_registration_revokes_the_headless_followup_source() {
        let mut log = FailureLog::new("ended-prompt-registration-revokes-followup-source");
        let mut reader = Some(tokio::spawn(async {}));
        let observed = tokio::time::timeout(
            Duration::from_secs(1),
            wait_for_prompt_socket_reader_exit(&mut reader),
        )
        .await;
        reader.take();
        let terminate = terminate_after_first_turn(false, false, false);
        log.record(format!(
            "reader_exit={observed:?} terminate_after_first_turn={terminate}"
        ));

        assert!(
            matches!(observed, Ok(Ok(()))),
            "the main loop must observe prompt-source completion"
        );
        assert!(
            terminate,
            "a headless client must become one-shot when its only follow-up source ends"
        );
    }

    #[tokio::test]
    async fn interactive_acp_prompt_subscriber_delivers_typed_socket_frame() {
        let mut log = FailureLog::new("interactive-prompt-subscriber-round-trip");
        let socket_dir = tempfile::tempdir().expect("prompt socket directory");
        let socket_path = socket_dir.path().join("task-manager.sock");
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)
            .expect("bind task-manager listener");
        let (prompt_tx, mut prompt_rx) = tokio::sync::mpsc::channel(PROMPT_SOCKET_QUEUE_CAPACITY);
        let reader_socket = socket_path.to_string_lossy().to_string();
        let reader = tokio::spawn(async move {
            spawn_send_prompt_socket_reader(
                reader_socket,
                "interactive-session".to_string(),
                prompt_tx,
                ah_core::structured_prompt::PromptOperationReplayCache::default(),
            )
            .await;
        });

        let mut server = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("prompt subscriber connection deadline")
            .expect("accept prompt subscriber");
        let registration = TaskManagerMessage::read_from(&mut server)
            .await
            .expect("read prompt subscriber registration");
        TaskManagerMessage::PromptSubscriberReady(1)
            .write_to(&mut server)
            .await
            .expect("write readiness acknowledgement");
        TaskManagerMessage::SendPromptOperation(
            ah_core::task_manager_wire::PromptOperationPayload {
                operation_id: b"operation-1".to_vec(),
                prompt: b"follow up".to_vec(),
            },
        )
        .write_to(&mut server)
        .await
        .expect("write stable prompt frame");
        let delivered = tokio::time::timeout(Duration::from_secs(2), prompt_rx.recv())
            .await
            .expect("prompt dispatch deadline")
            .expect("prompt channel remains open");
        let delivered_id = delivered.operation_id.clone();
        let delivered_text = delivered.text.clone();
        delivered.completed.send(Ok(())).expect("acknowledge ACP dispatch");
        let acknowledgement = TaskManagerMessage::read_from(&mut server)
            .await
            .expect("read prompt delivery acknowledgement");

        TaskManagerMessage::SendPromptOperation(
            ah_core::task_manager_wire::PromptOperationPayload {
                operation_id: b"operation-1".to_vec(),
                prompt: b"follow up".to_vec(),
            },
        )
        .write_to(&mut server)
        .await
        .expect("replay stable prompt frame");
        let replay_acknowledgement = TaskManagerMessage::read_from(&mut server)
            .await
            .expect("read replay acknowledgement");
        let duplicate_dispatch =
            tokio::time::timeout(Duration::from_millis(100), prompt_rx.recv()).await;
        log.record(format!(
            "registration={registration:?} delivered_id={delivered_id:?} \
             delivered_text={delivered_text:?} acknowledgement={acknowledgement:?} \
             replay_acknowledgement={replay_acknowledgement:?} \
             duplicate_dispatch={duplicate_dispatch:?}"
        ));

        assert_eq!(
            registration,
            TaskManagerMessage::RegisterPromptSubscriber(b"interactive-session".to_vec())
        );
        assert_eq!(delivered_id, "operation-1");
        assert_eq!(delivered_text, "follow up");
        assert_eq!(
            acknowledgement,
            TaskManagerMessage::PromptDeliveryAck(
                ah_core::task_manager_wire::PromptDeliveryAckPayload {
                    operation_id: b"operation-1".to_vec(),
                    accepted: 1,
                    detail: Vec::new(),
                }
            )
        );
        assert_eq!(replay_acknowledgement, acknowledgement);
        assert!(
            duplicate_dispatch.is_err(),
            "an accepted stable operation replay must not dispatch a second ACP turn"
        );

        drop(server);
        tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .expect("prompt subscriber shutdown deadline")
            .expect("prompt subscriber task");
    }

    /// The dispatch loop ends right after it dispatched a prompt (a turn that
    /// fails at once ends a headless session), and closing the reverse prompt
    /// source must still let the reader acknowledge that prompt as delivered.
    /// Aborting the reader there made the sender read an early EOF and report
    /// the delivered prompt as `delivery_uncertain`
    /// (`direct_session_activity::acp_model_error_finishes_session_and_publishes_report_and_monitor_event`).
    /// The single-threaded test runtime does not poll the reader between the
    /// dispatch completing and the close, which is the window the abort fell
    /// into. A prompt still queued when the loop ends is acknowledged as
    /// ambiguous, not left to an EOF.
    #[tokio::test]
    async fn closing_the_prompt_source_keeps_the_acknowledgement_of_a_dispatched_prompt() {
        let socket_dir = tempfile::tempdir().expect("prompt socket directory");
        let socket_path = socket_dir.path().join("task-manager.sock");
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)
            .expect("bind task-manager listener");
        let (prompt_tx, mut prompt_rx) = tokio::sync::mpsc::channel(PROMPT_SOCKET_QUEUE_CAPACITY);
        let socket = socket_path.to_string_lossy().to_string();
        let (stream, server) = tokio::join!(
            connect_send_prompt_socket(&socket, "closing-session"),
            async {
                let mut server = listener.accept().await.expect("accept prompt subscriber");
                TaskManagerMessage::read_from(&mut server).await.expect("read registration");
                TaskManagerMessage::PromptSubscriberReady(1)
                    .write_to(&mut server)
                    .await
                    .expect("write readiness acknowledgement");
                server
            }
        );
        let mut server = server;
        let stop = tokio_util::sync::CancellationToken::new();
        let reader = tokio::spawn(run_send_prompt_socket_reader(
            stream.expect("register the prompt subscriber"),
            "closing-session".to_string(),
            prompt_tx,
            ah_core::structured_prompt::PromptOperationReplayCache::default(),
            stop.clone(),
        ));
        let operation = |id: &[u8]| {
            TaskManagerMessage::SendPromptOperation(
                ah_core::task_manager_wire::PromptOperationPayload {
                    operation_id: id.to_vec(),
                    prompt: b"the prompt".to_vec(),
                },
            )
        };
        operation(b"dispatched").write_to(&mut server).await.expect("write the prompt");
        let dispatched = tokio::time::timeout(Duration::from_secs(2), prompt_rx.recv())
            .await
            .expect("prompt dispatch deadline")
            .expect("prompt channel remains open");
        // Dispatched, and the session ends before the reader runs again.
        dispatched.completed.send(Ok(())).expect("complete the dispatch");
        close_prompt_socket_reader(Some(reader), &stop, prompt_rx).await;

        let acknowledgement = tokio::time::timeout(
            Duration::from_secs(2),
            TaskManagerMessage::read_from(&mut server),
        )
        .await
        .expect("acknowledgement deadline")
        .expect("the reader acknowledges before it closes");
        assert_eq!(
            acknowledgement,
            TaskManagerMessage::PromptDeliveryAck(
                ah_core::task_manager_wire::PromptDeliveryAckPayload {
                    operation_id: b"dispatched".to_vec(),
                    accepted: 1,
                    detail: Vec::new(),
                }
            )
        );
        // Closed: nothing reads the socket any more, so a later prompt is
        // never acknowledged as delivered.
        let after_close = TaskManagerMessage::read_from(&mut server).await;
        assert!(
            after_close.is_err(),
            "the source is closed: {after_close:?}"
        );
    }

    /// The turn-control link registers the session it names, and each
    /// `InterruptTurn` the task manager sends on it reaches the client's
    /// dispatch loop (`specs/REST-Service/API.md` § Interrupt the Current
    /// Turn). Control: a frame not addressed to the link is passed over.
    ///
    /// @tag ah-tui acp
    /// @spec specs/REST-Service/API.md#interrupt-the-current-turn
    #[tokio::test]
    async fn the_turn_control_link_passes_each_interrupt_to_the_dispatch_loop() {
        let socket_dir = tempfile::tempdir().expect("socket directory");
        let socket_path = socket_dir.path().join("task-manager.sock");
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)
            .expect("bind task-manager listener");
        // The task manager reads the opener and echoes it: only an echoed
        // registration opens the link (`ah_agents::turn_control::connect`).
        let (stream, server) = tokio::join!(
            connect_turn_control(&socket_path, "interrupted-session"),
            async {
                let mut server = listener.accept().await.expect("accept the turn-control link");
                let opener =
                    TaskManagerMessage::read_from(&mut server).await.expect("read the opener");
                assert_eq!(
                    opener,
                    TaskManagerMessage::RegisterTurnControl(b"interrupted-session".to_vec())
                );
                opener.write_to(&mut server).await.expect("echo the registration");
                server
            }
        );
        let mut server = server;
        let (interrupt_tx, mut interrupt_rx) = tokio::sync::mpsc::unbounded_channel();
        let reader = tokio::spawn(run_turn_control_reader(
            stream.expect("open the turn-control link"),
            interrupt_tx,
        ));
        TaskManagerMessage::PtyResize((80, 24))
            .write_to(&mut server)
            .await
            .expect("write");
        TaskManagerMessage::InterruptTurn(ah_core::task_manager_wire::INTERRUPT_TURN_CURRENT)
            .write_to(&mut server)
            .await
            .expect("write the interrupt");
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), interrupt_rx.recv())
                .await
                .expect("the interrupt within 5 s"),
            Some(TurnControl::Interrupt)
        );
        TaskManagerMessage::DeliverQuestionAnswer(b"Allow once".to_vec())
            .write_to(&mut server)
            .await
            .expect("write an answer");
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(5), interrupt_rx.recv())
                .await
                .expect("the answer within 5 s"),
            Some(TurnControl::Answer("Allow once".to_string()))
        );
        assert!(
            interrupt_rx.try_recv().is_err(),
            "only the interrupt was passed on"
        );
        drop(server);
        tokio::time::timeout(std::time::Duration::from_secs(5), reader)
            .await
            .expect("the reader ends with the link")
            .expect("reader task");
    }

    /// While the client interrupted the turn, the agent's `stopReason:
    /// cancelled` (and the session's `Status { Cancelled }`) end that turn,
    /// not the session: they read as `end_turn` and `Paused`. Control: any
    /// other event passes unchanged and does not end the interrupted turn.
    ///
    /// @tag ah-tui acp
    /// @spec specs/REST-Service/API.md#interrupt-the-current-turn
    #[test]
    fn an_interrupted_turns_cancelled_end_reads_as_a_turn_end() {
        let ts = Utc::now();
        let (status, ended) = interrupted_turn_end(CoreSessionEvent::Status {
            status: TaskState::Cancelled,
            ts,
        });
        assert!(ended);
        assert!(matches!(
            status,
            CoreSessionEvent::Status {
                status: TaskState::Paused,
                ..
            }
        ));

        let raw = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({"id": 3, "result": {"stopReason": "cancelled"}})
                .to_string(),
            method: None,
            session_id: Some("s".to_string()),
            ts,
        };
        let (raw, ended) = interrupted_turn_end(raw);
        assert!(ended);
        let CoreSessionEvent::RawAcpMessage { raw_json, .. } = raw else {
            panic!("raw")
        };
        let value: serde_json::Value = serde_json::from_str(&raw_json).expect("json");
        assert_eq!(value["result"]["stopReason"], "end_turn");
        assert_eq!(value["id"], 3, "the rest of the message is kept");

        let (failed, ended) = interrupted_turn_end(CoreSessionEvent::Status {
            status: TaskState::Failed,
            ts,
        });
        assert!(
            !ended,
            "control: a failure does not end the interrupted turn"
        );
        assert!(matches!(
            failed,
            CoreSessionEvent::Status {
                status: TaskState::Failed,
                ..
            }
        ));
    }

    /// A prompt the reader queued but the dispatch loop never took is
    /// acknowledged as ambiguous when the source closes, promptly, instead of
    /// waiting out the dispatch timeout or ending in an EOF.
    #[tokio::test]
    async fn closing_the_prompt_source_resolves_a_queued_prompt_as_ambiguous() {
        let socket_dir = tempfile::tempdir().expect("prompt socket directory");
        let socket_path = socket_dir.path().join("task-manager.sock");
        let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)
            .expect("bind task-manager listener");
        let (prompt_tx, prompt_rx) = tokio::sync::mpsc::channel(PROMPT_SOCKET_QUEUE_CAPACITY);
        let socket = socket_path.to_string_lossy().to_string();
        let (stream, server) = tokio::join!(
            connect_send_prompt_socket(&socket, "queued-session"),
            async {
                let mut server = listener.accept().await.expect("accept prompt subscriber");
                TaskManagerMessage::read_from(&mut server).await.expect("read registration");
                TaskManagerMessage::PromptSubscriberReady(1)
                    .write_to(&mut server)
                    .await
                    .expect("write readiness acknowledgement");
                server
            }
        );
        let mut server = server;
        let stop = tokio_util::sync::CancellationToken::new();
        let reader = tokio::spawn(run_send_prompt_socket_reader(
            stream.expect("register the prompt subscriber"),
            "queued-session".to_string(),
            prompt_tx,
            ah_core::structured_prompt::PromptOperationReplayCache::default(),
            stop.clone(),
        ));
        TaskManagerMessage::SendPromptOperation(
            ah_core::task_manager_wire::PromptOperationPayload {
                operation_id: b"queued".to_vec(),
                prompt: b"the prompt".to_vec(),
            },
        )
        .write_to(&mut server)
        .await
        .expect("write the prompt");
        // Let the reader queue it.
        while prompt_rx.is_empty() {
            tokio::task::yield_now().await;
        }
        let started = std::time::Instant::now();
        close_prompt_socket_reader(Some(reader), &stop, prompt_rx).await;
        assert!(started.elapsed() < ACP_PROMPT_DISPATCH_TIMEOUT);
        let acknowledgement = TaskManagerMessage::read_from(&mut server)
            .await
            .expect("the queued prompt is acknowledged");
        let TaskManagerMessage::PromptDeliveryAck(ack) = acknowledgement else {
            panic!("expected an acknowledgement, got {acknowledgement:?}");
        };
        assert_eq!(ack.operation_id, b"queued");
        assert_eq!(
            ack.accepted, 2,
            "never dispatched, so not reported delivered"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn interactive_acp_prompt_dispatch_is_bounded_when_agent_stalls() {
        let mut log = FailureLog::new("interactive-prompt-dispatch-timeout");
        let task = tokio::spawn(async {
            await_structured_prompt_dispatch(std::future::pending::<anyhow::Result<()>>()).await
        });

        tokio::task::yield_now().await;
        tokio::time::advance(ACP_PROMPT_DISPATCH_TIMEOUT).await;
        let result = task.await.expect("bounded ACP dispatch task");
        log.record(format!("result={result:?}"));

        assert!(
            result
                .expect_err("stalled ACP dispatch must time out")
                .to_string()
                .contains("ACP prompt dispatch timed out")
        );
    }

    #[test]
    fn acp_agent_label_name_maps_known_binaries_and_falls_back() {
        let label =
            |cmd: &str| acp_agent_label_name(&AcpLaunchCommand::from_command_string(cmd).unwrap());
        // Known ACP binary stems map through AgentSoftware::from_str_flexible and
        // use the concise short_display_name.
        assert_eq!(label("codex-acp"), "Codex");
        assert_eq!(label("claude-code-acp"), "Claude");
        // Args after the binary are ignored — only the binary stem identifies it.
        assert_eq!(label("opencode-local acp"), "OpenCode");
        assert_eq!(label("goose acp"), "Goose");
        // A directory + extension is stripped before normalization.
        assert_eq!(label("/usr/local/bin/codex-acp"), "Codex");
        // Unknown binaries fall back to the raw file stem so the label is still
        // meaningful.
        assert_eq!(label("mock-agent --scenario foo.yaml"), "mock-agent");
    }

    struct InProcDaemon {
        _tmp: tempfile::TempDir,
        pid_file: PathBuf,
        control_sock: PathBuf,
        task_manager_sock: PathBuf,
        recordings_dir: PathBuf,
    }

    impl InProcDaemon {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("tmpdir");
            let pid_file = tmp.path().join("daemon.pid");
            let control_sock = tmp.path().join("daemon.sock");
            let task_manager_sock = tmp.path().join("tm.sock");
            let recordings_dir = tmp.path().join("recordings");
            std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
            Self {
                _tmp: tmp,
                pid_file,
                control_sock,
                task_manager_sock,
                recordings_dir,
            }
        }
    }

    /// Spawn a minimal in-proc daemon: binds the control + tm sockets,
    /// writes a PID file pointing at them, and dispatches incoming
    /// `task_manager_sock` connections through `RecordingAggregator`.
    async fn run_inproc_daemon(env: InProcDaemonHandles) -> anyhow::Result<()> {
        let InProcDaemonHandles {
            pid_file,
            control_sock,
            task_manager_sock,
            recordings_dir,
        } = env;
        let aggregator = RecordingAggregator::new(recordings_dir);
        let mut control_listener = ah_ipc::IpcListener::bind(&control_sock)?;
        let mut tm_listener = ah_ipc::IpcListener::bind(&task_manager_sock)?;

        // On Unix, `IpcListener::bind` creates a socket file at the given
        // path, so the daemon-client's `read_pid_file` poll - which waits
        // for `task_manager_sock.exists()` before dialing - observes the
        // socket coming online. On Windows the listener is a named pipe and
        // no file is ever created at the filesystem path, so that poll would
        // spin until timeout. Drop placeholder marker files so the poll sees
        // the sockets as published, faithfully emulating the Unix daemon.
        #[cfg(windows)]
        {
            let _ = std::fs::File::create(&control_sock);
            let _ = std::fs::File::create(&task_manager_sock);
        }

        let pid_contents = DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: control_sock.clone(),
            task_manager_sock: Some(task_manager_sock.clone()),
            ..Default::default()
        };
        write_pid_file_atomic(&pid_file, &pid_contents)?;

        // Drain control connections so `ensure_daemon_running` can hand
        // back a stream — we don't need to speak the control protocol for
        // this test, only accept.
        tokio::spawn(async move { while control_listener.accept().await.is_ok() {} });

        // Dispatch tm connections through the aggregator.
        tokio::spawn(async move {
            while let Ok(stream) = tm_listener.accept().await {
                let agg = aggregator.clone();
                tokio::spawn(async move {
                    let _ = agg.handle_connection(stream).await;
                });
            }
        });

        // Keep the spawner alive long enough for the test to run.
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    }

    #[derive(Clone)]
    struct InProcDaemonHandles {
        pid_file: PathBuf,
        control_sock: PathBuf,
        task_manager_sock: PathBuf,
        recordings_dir: PathBuf,
    }

    impl From<&InProcDaemon> for InProcDaemonHandles {
        fn from(d: &InProcDaemon) -> Self {
            Self {
                pid_file: d.pid_file.clone(),
                control_sock: d.control_sock.clone(),
                task_manager_sock: d.task_manager_sock.clone(),
                recordings_dir: d.recordings_dir.clone(),
            }
        }
    }

    fn make_inproc_client(env: &InProcDaemon, session_id: &str) -> DaemonSessionClient {
        let handles = InProcDaemonHandles::from(env);
        DaemonSessionClient::open_for_tests(
            session_id.to_string(),
            env.pid_file.clone(),
            env.control_sock.clone(),
            move |_opts: EnsureDaemonOptions| {
                let handles = handles.clone();
                Box::pin(async move {
                    let _ = run_inproc_daemon(handles).await;
                    Ok(())
                })
            },
        )
    }

    async fn wait_for_event_count(
        events_path: &std::path::Path,
        expected: usize,
        timeout: Duration,
    ) -> Vec<SessionEvent> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if events_path.exists() {
                if let Ok(events) = reconstruct_session_events(events_path) {
                    if events.len() >= expected {
                        return events;
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                let got = if events_path.exists() {
                    reconstruct_session_events(events_path).unwrap_or_default()
                } else {
                    Vec::new()
                };
                panic!(
                    "timed out waiting for {expected} events at {}; got {} so far",
                    events_path.display(),
                    got.len()
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// N1c: a `Thought` event sent through `spawn_task_event_forwarder`
    /// flows through the M9 `DaemonSessionClient` and lands in the
    /// daemon-hosted `events.ahr`. Reverting the migration breaks this
    /// test because the legacy code path bypasses the daemon entirely.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn forwarder_routes_thought_events_into_daemon_events_ahr() {
        let env = InProcDaemon::new();
        let session_id = "sess-42";
        let client = make_inproc_client(&env, session_id);
        let sender = super::spawn_task_event_forwarder_with_client(client, session_id.to_string());

        sender
            .send(CoreSessionEvent::Thought {
                thought: "hello".into(),
                reasoning: None,
                ts: Utc::now(),
            })
            .expect("send");

        // Drop the sender so the forwarder task drains the channel,
        // closes the client, and flushes events to disk.
        drop(sender);

        let events_path = events_ahr_path(&env.recordings_dir, session_id);
        let events = wait_for_event_count(&events_path, 1, Duration::from_secs(10)).await;
        assert_eq!(events.len(), 1, "expected exactly one event");
        match &events[0] {
            SessionEvent::Thought(ev) => {
                assert_eq!(String::from_utf8(ev.thought.clone()).unwrap(), "hello");
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
    }

    /// N1c continued: a terminal `RawAcpMessage` translates to a Status
    /// event (Paused) and reaches `events.ahr` through the daemon path.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn forwarder_routes_terminal_raw_acp_status_into_daemon_events_ahr() {
        let env = InProcDaemon::new();
        let session_id = "sess-99";
        let client = make_inproc_client(&env, session_id);
        let sender = super::spawn_task_event_forwarder_with_client(client, session_id.to_string());

        sender
            .send(CoreSessionEvent::RawAcpMessage {
                raw_json: serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "update": {
                            "stopReason": "end_turn"
                        }
                    }
                })
                .to_string(),
                method: Some("session/update".to_string()),
                session_id: Some(session_id.to_string()),
                ts: Utc::now(),
            })
            .expect("send");
        drop(sender);

        let events_path = events_ahr_path(&env.recordings_dir, session_id);
        let events = wait_for_event_count(&events_path, 1, Duration::from_secs(10)).await;
        match &events[0] {
            SessionEvent::Status(ev) => {
                assert_eq!(ev.status, SessionStatus::Paused);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
    }

    /// N2a: a `Status` event broadcast through the command-trace forwarder
    /// flows through the M9 `DaemonSessionClient` and lands in the daemon-
    /// hosted `events.ahr`. Reverting the M13b migration breaks this test
    /// because the legacy code path bypasses the daemon entirely.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn command_trace_forwarder_routes_status_into_daemon_events_ahr() {
        let env = InProcDaemon::new();
        let session_id = "sess-cmdtrace-1";
        let client = make_inproc_client(&env, session_id);
        let (tx, rx) = tokio::sync::broadcast::channel::<CoreSessionEvent>(16);
        let handle =
            super::spawn_command_trace_forwarder_with_client(client, rx, session_id.to_string());

        tx.send(CoreSessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        })
        .expect("broadcast send");

        // Drop the broadcaster so the forwarder closes the channel and
        // drains pending events into the daemon.
        drop(tx);
        // Bound the join to keep the test deterministic if the forwarder
        // misbehaves. 10s mirrors `wait_for_event_count`.
        let _ = tokio::time::timeout(Duration::from_secs(10), handle).await;

        let events_path = events_ahr_path(&env.recordings_dir, session_id);
        let events = wait_for_event_count(&events_path, 1, Duration::from_secs(10)).await;
        assert_eq!(events.len(), 1, "expected exactly one event");
        match &events[0] {
            SessionEvent::Status(ev) => {
                assert_eq!(ev.status, SessionStatus::Running);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
    }

    /// The direct route waits for a task-manager socket that appears after the
    /// client started — the daemon a cold `ah agent record` is still spawning —
    /// and then delivers the `model_selected` metadata it exists to carry,
    /// exactly once, after the runner registration. A daemon that is running
    /// (it holds its instance lock) is waited for past the absence grace.
    ///
    /// Before the fix the first connect's `ENOENT` was final, so a recorded
    /// ACP launch failed whenever its daemon was not up yet.
    ///
    /// @tag acp
    /// @tag recorder
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_socket_forwarder_waits_for_a_late_socket_and_delivers_model_metadata_once() {
        let mut log = FailureLog::new("direct-socket-waits-for-late-socket");
        let socket_dir = tempfile::tempdir().expect("socket directory");
        let socket_path = socket_dir.path().join("task-manager.sock");
        let pid_file = socket_dir.path().join("server.pid");
        // The daemon is starting: it holds its instance lock and has bound
        // nothing yet.
        let daemon = ah_server::pidfile::acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .expect("take the daemon instance lock")
        .expect("no other daemon holds it");

        // Bind only after the forwarder has started connecting.
        let late_path = socket_path.clone();
        let server = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let mut listener = ah_core::task_manager_ipc::IpcListener::bind(&late_path)
                .expect("bind the late task-manager listener");
            let mut stream = listener.accept().await.expect("accept the direct runner");
            let mut frames = Vec::new();
            // The runner closes its write half when its sender is dropped.
            while let Ok(frame) = TaskManagerMessage::read_from(&mut stream).await {
                frames.push(frame);
            }
            frames
        });

        let started = std::time::Instant::now();
        let sender = super::spawn_direct_socket_forwarder(
            socket_path.to_string_lossy().into_owned(),
            "late-socket-session".to_string(),
            super::DirectSocketWait::new(
                super::DirectSocketOwner::Daemon {
                    pid_file: pid_file.clone(),
                    recorder_spawns: true,
                    launch_observed: true,
                },
                tokio::time::Instant::now(),
            )
            .with_limits(Duration::from_secs(20), Duration::from_millis(150)),
        )
        .await;
        drop(daemon);
        log.record(format!(
            "forwarder={:?} after {:?}",
            sender.as_ref().map(|_| "connected"),
            started.elapsed()
        ));
        let sender = sender.expect("the direct route waits for a socket that is about to appear");
        sender
            .send(CoreSessionEvent::Orchestration {
                kind: ah_domain_types::OrchestrationKind::ModelSelected,
                target_session_id: Some("late-socket-session".into()),
                description: Some("Agent acknowledged its selected model".into()),
                payload: Some(serde_json::json!({"model": "late-socket-model"})),
                ts: Utc::now(),
            })
            .expect("queue model metadata");
        drop(sender);
        let frames = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("the forwarder closes its connection when its sender is dropped")
            .expect("listener task");
        log.record(format!("frames={frames:?}"));

        assert!(
            matches!(frames.first(), Some(TaskManagerMessage::RegisterRunner(_))),
            "the runner registers before it forwards: {frames:?}"
        );
        let models: Vec<serde_json::Value> = frames
            .iter()
            .filter_map(|frame| match frame {
                TaskManagerMessage::SessionEvent(SessionEvent::Orchestration(event))
                    if event.kind == b"model_selected" =>
                {
                    event.payload.as_deref().and_then(|raw| serde_json::from_slice(raw).ok())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            models,
            vec![serde_json::json!({"model": "late-socket-model"})],
            "model metadata arrives exactly once over the late socket: {frames:?}"
        );
        assert_eq!(frames.len(), 2, "nothing else is sent: {frames:?}");

        // A caller-owned socket that never appears still fails the requested
        // route once the budget is spent, rather than silently discarding
        // events.
        let never = socket_dir.path().join("never.sock");
        let started = std::time::Instant::now();
        let missing = super::spawn_direct_socket_forwarder(
            never.to_string_lossy().into_owned(),
            "never-socket-session".to_string(),
            super::DirectSocketWait::new(
                super::DirectSocketOwner::Caller,
                tokio::time::Instant::now(),
            )
            .with_limits(Duration::from_millis(300), Duration::ZERO),
        )
        .await;
        log.record(format!(
            "missing={:?} after {:?}",
            missing.as_ref().map(|_| "connected"),
            started.elapsed()
        ));
        assert!(missing.is_err(), "an absent socket fails after the budget");
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "the absent socket was waited for, not refused at once"
        );
    }

    /// The direct route to a daemon's socket stops waiting promptly once that
    /// daemon is gone, and says so: the daemon took its instance lock (it was
    /// starting), then exited without binding the socket — the shape of a
    /// daemon that cannot open its database. Nothing else is starting one, so
    /// the wait ends one absence grace later instead of at the two-minute
    /// budget, with an error naming the daemon's PID file and its exit.
    ///
    /// Before the fix the wait polled the socket alone and failed only when
    /// the whole budget was spent, with a bare `ENOENT`.
    ///
    /// @tag acp
    /// @tag recorder
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_socket_forwarder_stops_waiting_once_its_daemon_exits() {
        let mut log = FailureLog::new("direct-socket-daemon-exits");
        let dir = tempfile::tempdir().expect("daemon directory");
        let socket_path = dir.path().join("task-manager.sock");
        let pid_file = dir.path().join("server.pid");
        let daemon = ah_server::pidfile::acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .expect("take the daemon instance lock")
        .expect("no other daemon holds it");
        // The daemon dies during initialisation, never binding its socket.
        let exits = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(daemon);
        });

        let started = std::time::Instant::now();
        let result = super::spawn_direct_socket_forwarder(
            socket_path.to_string_lossy().into_owned(),
            "dead-daemon-session".to_string(),
            super::DirectSocketWait::new(
                super::DirectSocketOwner::Daemon {
                    pid_file: pid_file.clone(),
                    recorder_spawns: true,
                    launch_observed: true,
                },
                tokio::time::Instant::now(),
            )
            .with_limits(
                super::daemon_socket_connect_budget(),
                Duration::from_secs(1),
            ),
        )
        .await;
        let took = started.elapsed();
        exits.await.expect("daemon task");
        let error = result.as_ref().err().map(|error| format!("{error:#}"));
        log.record(format!(
            "result_ok={} error={error:?} after {took:?}",
            result.is_ok()
        ));

        let error = error.expect("the route fails once its daemon is gone");
        assert!(
            took < Duration::from_secs(20),
            "gave up promptly, not after the {:?} budget: took {took:?}; log: {}",
            super::daemon_socket_connect_budget(),
            log.path.display()
        );
        assert!(
            error.contains(&format!("for the daemon (PID file {})", pid_file.display()))
                && error.contains("exited without binding it"),
            "the error names the daemon and why the wait gave up: {error}"
        );
    }

    /// Every rule of the wait for a direct socket, one observation at a time:
    /// a running or starting daemon is waited for up to the budget, a daemon
    /// that is gone only for the absence grace, a daemon serving another
    /// socket not at all, and a caller-owned socket only for its short bound.
    ///
    /// @tag acp
    /// @tag recorder
    #[test]
    fn direct_socket_wait_keeps_waiting_only_while_a_daemon_can_still_bind_the_socket() {
        use super::{DirectSocketOwner, DirectSocketWait, DirectSocketWaitStep};
        use ah_server::client::DaemonStartState::{Absent, Running, Starting, Unobservable};
        let mut log = FailureLog::new("direct-socket-wait-rules");
        let socket = PathBuf::from("/run/ah/task-manager.sock");
        // The launch saw the daemon's state, as it does whenever the daemon
        // is running or being started: a view with no lock file in it is one
        // a sandbox hides (see
        // `direct_socket_wait_gives_up_on_a_daemon_nobody_ever_started`).
        let daemon = DirectSocketOwner::Daemon {
            pid_file: PathBuf::from("/run/ah/server.pid"),
            recorder_spawns: true,
            launch_observed: true,
        };
        let budget = Duration::from_secs(120);
        let grace = Duration::from_secs(10);
        let t0 = tokio::time::Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let published = |served: Option<&str>| ah_server::pidfile::DaemonPidFile {
            pid: 4242,
            version: "test".into(),
            started_at: "now".into(),
            control_sock: PathBuf::from("/run/ah/control.sock"),
            task_manager_sock: served.map(PathBuf::from),
            ..Default::default()
        };
        let mut run =
            |owner: &DirectSocketOwner,
             steps: &[(u64, Option<ah_server::client::DaemonStartState>)]| {
                let mut wait = DirectSocketWait::new(owner.clone(), t0).with_limits(budget, grace);
                let verdicts: Vec<DirectSocketWaitStep> = steps
                    .iter()
                    .map(|(secs, state)| wait.assess(at(*secs), &socket, state.clone()))
                    .collect();
                log.record(format!("{owner:?} {steps:?} -> {verdicts:?}"));
                verdicts
            };
        let retries = |verdicts: &[DirectSocketWaitStep]| {
            verdicts.iter().all(|verdict| *verdict == DirectSocketWaitStep::Retry)
        };
        let gives_up_with = |verdict: &DirectSocketWaitStep, needle: &str| matches!(verdict, DirectSocketWaitStep::GiveUp(reason) if reason.contains(needle));

        // A daemon that started, ran and exited, with nobody starting another:
        // waited for one grace after it was last seen, then reported as exited.
        let verdicts = run(
            &daemon,
            &[
                (0, Some(Starting)),
                (2, Some(Running { published: None })),
                (5, Some(Absent)),
                (11, Some(Absent)),
                (12, Some(Absent)),
            ],
        );
        assert!(retries(&verdicts[..4]), "{verdicts:?}");
        assert!(
            gives_up_with(&verdicts[4], "the daemon exited without binding it"),
            "{verdicts:?}"
        );

        // A recorder whose daemon dies during initialisation retries on every
        // event it sends, so absence never lasts a grace: the second attempt
        // that ends without a running daemon ends the wait.
        let verdicts = run(
            &daemon,
            &[
                (0, Some(Starting)),
                (2, Some(Absent)),
                (4, Some(Starting)),
                (6, Some(Absent)),
            ],
        );
        assert!(retries(&verdicts[..3]), "{verdicts:?}");
        assert!(
            gives_up_with(
                &verdicts[3],
                "every daemon started for it exited before binding it"
            ),
            "{verdicts:?}"
        );

        // One attempt that ended early (a send gave up on a slow discovery)
        // followed by a daemon that runs and keeps migrating is waited for.
        let verdicts = run(
            &daemon,
            &[
                (0, Some(Starting)),
                (2, Some(Absent)),
                (3, Some(Running { published: None })),
                (100, Some(Running { published: None })),
            ],
        );
        assert!(retries(&verdicts), "{verdicts:?}");

        // No daemon ever ran or started.
        let verdicts = run(
            &daemon,
            &[(0, Some(Absent)), (9, Some(Absent)), (10, Some(Absent))],
        );
        assert!(retries(&verdicts[..2]), "{verdicts:?}");
        assert!(gives_up_with(&verdicts[2], "never started"), "{verdicts:?}");

        // A daemon that runs (migrating, say) or is being respawned is waited
        // for until the budget, however long past the grace.
        for state in [Running { published: None }, Starting, Unobservable] {
            let verdicts = run(
                &daemon,
                &[(0, Some(state.clone())), (119, Some(state.clone()))],
            );
            assert!(retries(&verdicts), "{state:?}: {verdicts:?}");
            let verdicts = run(&daemon, &[(120, Some(state.clone()))]);
            assert!(
                gives_up_with(&verdicts[0], "timed out"),
                "{state:?}: {verdicts:?}"
            );
        }

        // A running daemon that published another socket, or none, will never
        // bind this one.
        let verdicts = run(
            &daemon,
            &[(
                1,
                Some(Running {
                    published: Some(Box::new(published(Some("/run/ah/other.sock")))),
                }),
            )],
        );
        assert!(
            gives_up_with(&verdicts[0], "/run/ah/other.sock instead"),
            "{verdicts:?}"
        );
        let verdicts = run(
            &daemon,
            &[(
                1,
                Some(Running {
                    published: Some(Box::new(published(None))),
                }),
            )],
        );
        assert!(
            gives_up_with(&verdicts[0], "serves no task-manager socket"),
            "{verdicts:?}"
        );
        // ... while one serving this socket is about to accept on it.
        let verdicts = run(
            &daemon,
            &[(
                1,
                Some(Running {
                    published: Some(Box::new(published(Some("/run/ah/task-manager.sock")))),
                }),
            )],
        );
        assert!(retries(&verdicts), "{verdicts:?}");

        // A caller-owned socket gets its short bound and no daemon reasoning.
        let caller = DirectSocketOwner::Caller;
        let mut wait = DirectSocketWait::new(caller.clone(), t0);
        let early = wait.assess(t0 + Duration::from_secs(4), &socket, None);
        let late = wait.assess(t0 + super::CALLER_SOCKET_CONNECT_BUDGET, &socket, None);
        log.record(format!("caller: {early:?} {late:?}"));
        assert_eq!(early, DirectSocketWaitStep::Retry);
        assert!(
            gives_up_with(&late, "its owner binds it before starting"),
            "{late:?}"
        );
    }

    /// With daemon auto-spawn disabled (`AH_DAEMON_CLIENT_NO_AUTOSPAWN`,
    /// inherited from the recorder), the wait for the daemon's socket lasts as
    /// long as the recorder's own discovery — the full budget — however long
    /// no daemon runs or starts, and through a daemon that exits before the
    /// one that will serve the session arrives. The recorder holds no spawn
    /// lock in that mode, so absence is the normal state of its wait.
    ///
    /// Before this the wrapper applied its absence grace and gave up after
    /// 10 s while the recorder kept waiting for 120 s; the first assertion
    /// failed on that code.
    ///
    /// @tag acp
    /// @tag recorder
    #[test]
    fn direct_socket_wait_without_autospawn_waits_as_long_as_the_recorder() {
        use super::{DirectSocketOwner, DirectSocketWait, DirectSocketWaitStep};
        use ah_server::client::DaemonStartState::{Absent, Running, Starting};
        let mut log = FailureLog::new("direct-socket-wait-no-autospawn");
        let socket = PathBuf::from("/run/ah/task-manager.sock");
        let pid_file = PathBuf::from("/run/ah/server.pid");
        let t0 = tokio::time::Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);

        let owner = |no_autospawn: Option<&str>| {
            DirectSocketOwner::from_vars(|name| match name {
                ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV => {
                    Some(pid_file.clone().into_os_string())
                }
                ah_server::client::NO_AUTOSPAWN_ENV_VAR => no_autospawn.map(Into::into),
                _ => None,
            })
        };
        let waiting_for_others = owner(Some("1"));
        let recorder_spawns = owner(None);
        log.record(format!(
            "no_autospawn -> {waiting_for_others:?}; default -> {recorder_spawns:?}"
        ));
        assert_eq!(
            waiting_for_others,
            DirectSocketOwner::Daemon {
                pid_file: pid_file.clone(),
                recorder_spawns: false,
                launch_observed: false,
            },
            "the switch is read the way the recorder reads it: set at all means set"
        );
        assert_eq!(
            recorder_spawns,
            DirectSocketOwner::Daemon {
                pid_file: pid_file.clone(),
                recorder_spawns: true,
                launch_observed: false,
            }
        );

        let steps = [
            (0, Absent),
            (10, Absent),
            (11, Absent),
            (30, Starting),
            (31, Running { published: None }),
            (32, Absent),
            (40, Starting),
            (41, Absent),
            (119, Absent),
            (120, Absent),
        ];
        let mut wait = DirectSocketWait::new(waiting_for_others, t0);
        let verdicts: Vec<DirectSocketWaitStep> = steps
            .iter()
            .map(|(secs, state)| wait.assess(at(*secs), &socket, Some(state.clone())))
            .collect();
        log.record(format!("no_autospawn: {steps:?} -> {verdicts:?}"));
        assert!(
            verdicts[..steps.len() - 1]
                .iter()
                .all(|verdict| *verdict == DirectSocketWaitStep::Retry),
            "an absent daemon is waited for up to the recorder's budget: {verdicts:?}; log: {}",
            log.path.display()
        );
        assert!(
            matches!(
                verdicts.last(),
                Some(DirectSocketWaitStep::GiveUp(reason))
                    if reason.contains("timed out") && reason.contains("auto-spawn is disabled")
            ),
            "the budget still ends the wait, saying why the daemon was never started: \
             {verdicts:?}"
        );

        // The same absence with the recorder spawning the daemon ends at the
        // grace: nobody is starting one.
        let mut wait = DirectSocketWait::new(recorder_spawns, t0);
        let verdict = [0, 10]
            .map(|secs| wait.assess(at(secs), &socket, Some(Absent)))
            .last()
            .cloned()
            .expect("two verdicts");
        log.record(format!("recorder_spawns: {verdict:?}"));
        assert!(
            matches!(&verdict, DirectSocketWaitStep::GiveUp(reason) if reason.contains("never started")),
            "{verdict:?}"
        );
    }

    /// A daemon whose PID file has no lock file beside it, which the launch
    /// did not see either, is one nobody has run or started there: the wait
    /// for its socket gives up after the absence grace, naming the daemon,
    /// as for an absent one. A recorder that takes the spawn lock within the
    /// grace is still waited for, and a launch that did see the daemon's
    /// state (a sandbox hides it from the wrapper) still waits the budget out.
    ///
    /// Before this an unobservable daemon was waited for until the budget
    /// whoever had seen it, so a recorded launch whose wrapper was handed a
    /// socket no daemon would bind sat until the ACP client's watchdog
    /// (the resolved issue `2026-11-24-a-recorded-real-acp-cells-agent-start-waits-on-a-daemon-socket-nothing-serves`);
    /// the first give-up assertion failed on that code.
    ///
    /// @tag acp
    /// @tag recorder
    /// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
    #[test]
    fn direct_socket_wait_gives_up_on_a_daemon_nobody_ever_started() {
        use super::{DirectSocketOwner, DirectSocketWait, DirectSocketWaitStep};
        use ah_server::client::DaemonStartState::{Running, Starting, Unobservable};
        let mut log = FailureLog::new("direct-socket-wait-never-started");
        let socket = PathBuf::from("/run/ah/task-manager.sock");
        let pid_file = PathBuf::from("/run/ah/server.pid");
        let t0 = tokio::time::Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let owner = |observed: Option<&str>| {
            DirectSocketOwner::from_vars(|name| match name {
                ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV => {
                    Some(pid_file.clone().into_os_string())
                }
                ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV => {
                    observed.map(Into::into)
                }
                _ => None,
            })
        };
        let unseen = owner(None);
        let seen = owner(Some("1"));
        log.record(format!("unseen={unseen:?} seen={seen:?}"));
        assert_eq!(
            (&unseen, &seen),
            (
                &DirectSocketOwner::Daemon {
                    pid_file: pid_file.clone(),
                    recorder_spawns: true,
                    launch_observed: false,
                },
                &DirectSocketOwner::Daemon {
                    pid_file: pid_file.clone(),
                    recorder_spawns: true,
                    launch_observed: true,
                }
            ),
            "the launch's observation is read from its variable; log: {}",
            log.path.display()
        );
        let mut run = |owner: &DirectSocketOwner,
                       steps: &[(u64, ah_server::client::DaemonStartState)]| {
            let mut wait = DirectSocketWait::new(owner.clone(), t0)
                .with_limits(Duration::from_secs(120), Duration::from_secs(10));
            let verdicts: Vec<DirectSocketWaitStep> = steps
                .iter()
                .map(|(secs, state)| wait.assess(at(*secs), &socket, Some(state.clone())))
                .collect();
            log.record(format!("{owner:?} {steps:?} -> {verdicts:?}"));
            verdicts
        };
        let retries = |verdicts: &[DirectSocketWaitStep]| {
            verdicts.iter().all(|verdict| *verdict == DirectSocketWaitStep::Retry)
        };

        let verdicts = run(
            &unseen,
            &[(0, Unobservable), (9, Unobservable), (10, Unobservable)],
        );
        assert!(retries(&verdicts[..2]), "{verdicts:?}");
        assert!(
            matches!(
                &verdicts[2],
                DirectSocketWaitStep::GiveUp(reason)
                    if reason.contains(&format!("(PID file {})", pid_file.display()))
                        && reason.contains("never started")
                        && reason.contains("no daemon lock file")
            ),
            "a daemon nobody started is given up on after the grace, by name: {verdicts:?}"
        );

        // The recorder takes the spawn lock within the grace: a cold start.
        let verdicts = run(
            &unseen,
            &[
                (0, Unobservable),
                (2, Starting),
                (3, Running { published: None }),
                (100, Running { published: None }),
            ],
        );
        assert!(retries(&verdicts), "{verdicts:?}");

        // The launch saw the daemon: the wrapper's view is hidden from it.
        let verdicts = run(&seen, &[(0, Unobservable), (119, Unobservable)]);
        assert!(retries(&verdicts), "{verdicts:?}");
    }

    /// End to end over the real filesystem and socket connect (no fakes):
    /// a direct route naming a PID file at which no daemon was ever run or
    /// started, by a launch that saw none, fails within a few seconds with an
    /// error naming that daemon, not at the two-minute budget the ACP client's
    /// watchdog outlasts. This is the shape of
    /// `remote_agent_matrix_qwen_real_agent_over_ssh` before its launch
    /// stopped choosing the route
    /// (the resolved issue `2026-11-24-a-recorded-real-acp-cells-agent-start-waits-on-a-daemon-socket-nothing-serves`).
    ///
    /// Before the fix the forwarder kept retrying (`state=Unobservable`) and
    /// the bounded wait below expired.
    ///
    /// @tag acp
    /// @tag recorder
    /// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_socket_forwarder_fails_promptly_for_a_daemon_nobody_started() {
        let mut log = FailureLog::new("direct-socket-daemon-never-started");
        let dir = tempfile::tempdir().expect("daemon directory");
        let socket_path = dir.path().join("task-manager.sock");
        let pid_file = dir.path().join("server.pid");

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            super::spawn_direct_socket_forwarder(
                socket_path.to_string_lossy().into_owned(),
                "never-started-daemon-session".to_string(),
                super::DirectSocketWait::new(
                    super::DirectSocketOwner::Daemon {
                        pid_file: pid_file.clone(),
                        recorder_spawns: true,
                        launch_observed: false,
                    },
                    tokio::time::Instant::now(),
                )
                .with_limits(
                    super::daemon_socket_connect_budget(),
                    Duration::from_secs(1),
                ),
            ),
        )
        .await;
        let took = started.elapsed();
        let outcome = match &result {
            Err(_) => "still waiting".to_string(),
            Ok(Ok(_)) => "connected".to_string(),
            Ok(Err(error)) => format!("{error:#}"),
        };
        log.record(format!("outcome={outcome:?} after {took:?}"));

        let Ok(Err(error)) = result else {
            panic!(
                "the route must fail promptly for a daemon nobody started: {outcome} after \
                 {took:?}; log: {}",
                log.path.display()
            );
        };
        let error = format!("{error:#}");
        assert!(
            error.contains(&format!("for the daemon (PID file {})", pid_file.display()))
                && error.contains("never started"),
            "the error names the daemon and why the wait gave up: {error}; log: {}",
            log.path.display()
        );
    }

    #[tokio::test]
    async fn command_trace_direct_mode_reuses_task_event_forwarder_and_terminates() {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-tui");
        std::fs::create_dir_all(&log_dir).expect("create command-trace test log directory");
        let log_path = log_dir.join(format!(
            "acp-command-trace-direct-route-{}.log",
            uuid::Uuid::new_v4()
        ));

        let (trace_tx, trace_rx) = tokio::sync::broadcast::channel(4);
        let (task_event_tx, mut task_event_rx) = tokio::sync::mpsc::unbounded_channel();
        let handle = super::spawn_command_trace_forwarder_for_mode(
            trace_rx,
            "direct-session".to_string(),
            Some(task_event_tx),
            true,
        )
        .expect("direct command-trace forwarder must use the task-event sender");
        trace_tx
            .send(CoreSessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            })
            .expect("send command-trace event");
        let received = tokio::time::timeout(Duration::from_secs(2), task_event_rx.recv()).await;
        drop(trace_tx);
        let joined = tokio::time::timeout(Duration::from_secs(2), handle).await;
        let (_missing_tx, missing_rx) = tokio::sync::broadcast::channel(1);
        let missing_sender = super::spawn_command_trace_forwarder_for_mode(
            missing_rx,
            "missing-direct-session".to_string(),
            None,
            true,
        );
        let missing_socket_path = format!("/tmp/ah-missing-task-manager-{}.sock", Uuid::new_v4());
        let missing_socket = super::spawn_direct_socket_forwarder(
            missing_socket_path,
            "missing-socket-session".to_string(),
            super::DirectSocketWait::new(
                super::DirectSocketOwner::Caller,
                tokio::time::Instant::now(),
            )
            .with_limits(Duration::from_millis(200), Duration::ZERO),
        )
        .await;

        std::fs::write(
            &log_path,
            format!(
                "direct_values=1,true,TRUE\nreceived={received:?}\njoined={joined:?}\nmissing_sender={missing_sender:?}\nmissing_socket={missing_socket:?}\n"
            ),
        )
        .unwrap_or_else(|error| panic!("write {}: {error}", log_path.display()));
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(super::direct_task_manager_requested(Some("1")));
        assert!(super::direct_task_manager_requested(Some("true")));
        assert!(super::direct_task_manager_requested(Some("TRUE")));
        assert!(!super::direct_task_manager_requested(Some("0")));
        assert!(!super::direct_task_manager_requested(None));
        assert!(
            matches!(
                received,
                Ok(Some(CoreSessionEvent::Status {
                    status: TaskState::Running,
                    ..
                }))
            ),
            "direct command-trace event did not reach the shared task-event forwarder; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            matches!(joined, Ok(Ok(()))),
            "direct command-trace forwarder did not terminate after its source closed; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            missing_sender.is_err(),
            "direct mode must fail instead of draining and discarding events without a task-event sender; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            missing_socket.is_err(),
            "direct mode must fail before accepting events when its socket is unavailable; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
    }

    #[test]
    fn raw_acp_terminal_end_turn_maps_to_status_paused() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "stopReason": "end_turn"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Paused
            ),
            "expected terminal raw ACP stopReason to map to paused (idle-repromptable) status"
        );
    }

    #[test]
    fn raw_acp_cancelled_maps_to_status_cancelled() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "result": {
                    "stopReason": "cancelled"
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Cancelled
            ),
            "expected cancelled stopReason to map to cancelled status"
        );
    }

    #[test]
    fn raw_acp_non_terminal_stop_reason_is_not_forwarded() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "method": "session/update",
                "params": {
                    "update": {
                        "stopReason": "tool_use"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "non-terminal stop reasons should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_non_session_method_is_not_forwarded() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "params": {
                    "stopReason": "end_turn"
                }
            })
            .to_string(),
            method: Some("session/request_permission".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "non-session/update raw messages should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_session_update_session_complete_maps_to_status_paused() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "session_complete"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Paused
            ),
            "session_complete updates should emit paused (idle-repromptable) status"
        );
    }

    #[test]
    fn raw_acp_session_update_waiting_for_input_maps_to_status_paused() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "waiting_for_input"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Paused
            ),
            "waiting_for_input updates should emit paused (idle-repromptable) status"
        );
    }

    #[test]
    fn raw_acp_session_update_session_ended_failure_maps_to_status_failed() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "session_ended",
                        "success": false,
                        "exitCode": 1
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Failed
            ),
            "session_ended with success=false should emit failed status"
        );
    }

    #[test]
    fn raw_acp_prompt_answer_without_stop_reason_maps_to_status_paused() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-1",
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": "All set. I completed the requested change."
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Paused
            ),
            "expected answered prompt response without stopReason to map to paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_answer_with_null_error_maps_to_status_paused() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-1",
                "error": null,
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": "All set. I completed the requested change."
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Paused
            ),
            "null error prompt responses should still map to paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_tool_use_without_stop_reason_is_not_forwarded() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-2",
                "result": {
                    "content": [
                        {
                            "type": "tool_use",
                            "name": "shell",
                            "id": "tool-123",
                            "input": {
                                "command": "ls"
                            }
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "tool-use responses without stopReason should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_nested_message_output_text_maps_to_status_paused() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-3",
                "result": {
                    "output": [
                        {
                            "type": "message",
                            "role": "assistant",
                            "content": [
                                {
                                    "type": "output_text",
                                    "text": "done"
                                }
                            ]
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Paused
            ),
            "nested output_text prompt responses should emit paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_nested_message_tool_use_without_stop_reason_is_not_forwarded() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-4",
                "result": {
                    "output": [
                        {
                            "type": "message",
                            "role": "assistant",
                            "content": [
                                {
                                    "type": "tool_use",
                                    "name": "shell",
                                    "id": "tool-234",
                                    "input": {
                                        "command": "ls"
                                    }
                                }
                            ]
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "nested tool_use prompt responses without stopReason should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_wrapped_output_text_maps_to_status_paused() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-5",
                "result": {
                    "response": {
                        "output": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {
                                        "type": "output_text",
                                        "text": "done"
                                    }
                                ]
                            }
                        ]
                    }
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            matches!(
                converted,
                Some(SessionEvent::Status(status_ev))
                    if status_ev.status == SessionStatus::Paused
            ),
            "wrapped output_text prompt responses should emit paused status"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_wrapped_tool_use_without_stop_reason_is_not_forwarded() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-6",
                "result": {
                    "response": {
                        "output": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {
                                        "type": "tool_use",
                                        "name": "shell",
                                        "id": "tool-345",
                                        "input": {
                                            "command": "ls"
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "wrapped tool_use prompt responses without stopReason should not emit terminal status events"
        );
    }

    #[test]
    fn raw_acp_prompt_response_with_function_call_output_without_stop_reason_is_not_forwarded() {
        let event = CoreSessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-7",
                "result": {
                    "output": [
                        {
                            "type": "function_call_output",
                            "call_id": "call-1",
                            "output": "command output"
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: Utc::now(),
        };

        let converted = task_event_to_session_event("sess-1", &event);
        assert!(
            converted.is_none(),
            "function_call_output responses without stopReason should not emit terminal status events"
        );
    }

    #[test]
    fn persistent_acp_model_failure_ends_the_client() {
        let log_path = std::env::temp_dir().join(format!(
            "persistent_acp_model_failure_ends_the_client-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            "Running persistent_acp_model_failure_ends_the_client\n",
        )
        .unwrap();
        let event = CoreSessionEvent::Status {
            status: TaskState::Failed,
            ts: chrono::Utc::now(),
        };
        assert_eq!(
            super::client_final_status(&event, false),
            Some(TaskState::Failed)
        );
        let idle = CoreSessionEvent::Status {
            status: TaskState::Paused,
            ts: chrono::Utc::now(),
        };
        assert_eq!(super::client_final_status(&idle, false), None);
    }

    #[derive(Default)]
    struct RecordingSession {
        calls: Vec<String>,
    }

    #[async_trait::async_trait]
    impl AcpSession for RecordingSession {
        async fn start(&mut self) -> anyhow::Result<()> {
            self.calls.push("start".to_string());
            Ok(())
        }

        async fn set_model(&mut self, model_id: &str) -> anyhow::Result<()> {
            self.calls.push(format!("set_model:{model_id}"));
            Ok(())
        }

        async fn send_prompt(&mut self, prompt: &str) -> anyhow::Result<()> {
            self.calls.push(format!("prompt:{prompt}"));
            Ok(())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sets_model_before_sending_prompt() {
        let mut session = RecordingSession::default();
        let config = AcpClientConfig {
            acp_command: AcpLaunchCommand::from_command_string("mock-agent")
                .expect("mock agent cmd"),
            model_id: Some("openai/gpt-5.2-codex".to_string()),
            prompt: Some("hello".to_string()),
            non_interactive: false,
            output_format: ah_domain_types::OutputFormat::Text,
            session_home: None,
            task_manager_socket: None,
            stdio_bridge: false,
        };

        start_session_and_send_initial_prompt(&mut session, &config, config.non_interactive)
            .await
            .expect("runner");

        assert_eq!(
            session.calls,
            vec![
                "start".to_string(),
                "set_model:gpt-5.2-codex".to_string(),
                "prompt:hello".to_string()
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn strips_openai_effort_suffixes_for_codex_models() {
        let mut session = RecordingSession::default();
        let config = AcpClientConfig {
            acp_command: AcpLaunchCommand::from_command_string("mock-agent")
                .expect("mock agent cmd"),
            model_id: Some("gpt-5.2-codex/xhigh".to_string()),
            prompt: Some("hello".to_string()),
            non_interactive: false,
            output_format: ah_domain_types::OutputFormat::Text,
            session_home: None,
            task_manager_socket: None,
            stdio_bridge: false,
        };

        start_session_and_send_initial_prompt(&mut session, &config, config.non_interactive)
            .await
            .expect("runner");

        assert_eq!(
            session.calls,
            vec![
                "start".to_string(),
                "set_model:gpt-5.2-codex".to_string(),
                "prompt:hello".to_string()
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn claude_acp_selects_no_model_unless_requested() {
        let log_path = std::env::temp_dir().join(format!(
            "claude_acp_selects_no_model_unless_requested-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            "Running claude_acp_selects_no_model_unless_requested\n",
        )
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let mut session = RecordingSession::default();
        let config = AcpClientConfig {
            acp_command: AcpLaunchCommand::from_command_string("claude-code-acp")
                .expect("mock agent cmd"),
            model_id: None,
            prompt: Some("hello".to_string()),
            non_interactive: false,
            output_format: ah_domain_types::OutputFormat::Text,
            session_home: Some(home.path().to_path_buf()),
            task_manager_socket: None,
            stdio_bridge: false,
        };

        start_session_and_send_initial_prompt(&mut session, &config, config.non_interactive)
            .await
            .expect("runner");

        assert_eq!(
            session.calls,
            vec!["start".to_string(), "prompt:hello".to_string()],
            "no model was requested, so none is selected: {log_path:?}"
        );
        std::fs::create_dir(home.path().join(".claude")).unwrap();
        std::fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"model":"native-account-choice"}"#,
        )
        .unwrap();
        let mut session = RecordingSession::default();
        start_session_and_send_initial_prompt(&mut session, &config, config.non_interactive)
            .await
            .expect("native model runner");
        assert_eq!(session.calls, vec!["start", "prompt:hello"], "{log_path:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn does_not_set_model_when_absent() {
        let mut session = RecordingSession::default();
        let config = AcpClientConfig {
            acp_command: AcpLaunchCommand::from_command_string("mock-agent")
                .expect("mock agent cmd"),
            model_id: None,
            prompt: Some("hello".to_string()),
            non_interactive: false,
            output_format: ah_domain_types::OutputFormat::Text,
            session_home: None,
            task_manager_socket: None,
            stdio_bridge: false,
        };

        start_session_and_send_initial_prompt(&mut session, &config, config.non_interactive)
            .await
            .expect("runner");

        assert_eq!(
            session.calls,
            vec!["start".to_string(), "prompt:hello".to_string()]
        );
    }

    #[test]
    fn tui_acp_session_ids_are_uuid_shaped() {
        let session_id = new_tui_acp_session_id();

        uuid::Uuid::parse_str(&session_id)
            .unwrap_or_else(|err| panic!("session id should parse as UUID: {session_id}: {err}"));
    }

    #[test]
    fn agent_env_vars_sets_home_when_session_home_provided() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let home_value = dir.path().to_string_lossy().to_string();

        let env_vars = agent_env_vars_with_session_home(
            vec![
                ("HOME".to_string(), "/old".to_string()),
                ("FOO".to_string(), "bar".to_string()),
            ],
            Some(dir.path()),
        );

        assert_eq!(
            env_vars.iter().filter(|(key, _)| key == "HOME").count(),
            1,
            "expected HOME to be overridden, got env_vars={env_vars:?}"
        );
        assert!(
            env_vars.iter().any(|(key, value)| key == "HOME" && value == &home_value),
            "expected HOME={home_value}, got env_vars={env_vars:?}"
        );
        assert!(
            env_vars.iter().any(|(key, value)| key == "FOO" && value == "bar"),
            "expected FOO to be preserved, got env_vars={env_vars:?}"
        );
    }

    #[test]
    fn agent_env_vars_forward_grok_wrapper_env_to_agent() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let home_value = dir.path().to_string_lossy().to_string();
        let grok_home = dir.path().join(".grok").to_string_lossy().to_string();

        let env_vars = agent_env_vars_with_session_home_and_passthrough(
            vec![
                ("HOME".to_string(), "/old-home".to_string()),
                ("GROK_HOME".to_string(), "/old-grok".to_string()),
            ],
            Some(dir.path()),
            vec![
                ("GROK_HOME".to_string(), grok_home.clone()),
                (
                    "GROK_CLI_CHAT_PROXY_BASE_URL".to_string(),
                    "http://127.0.0.1:43827/v1".to_string(),
                ),
                ("XAI_API_KEY".to_string(), "xai-test-key".to_string()),
            ],
        );

        assert_eq!(
            env_vars.iter().filter(|(key, _)| key == "HOME").count(),
            1,
            "expected HOME to be set once, got env_vars={env_vars:?}"
        );
        assert!(
            env_vars.iter().any(|(key, value)| key == "HOME" && value == &home_value),
            "expected HOME={home_value}, got env_vars={env_vars:?}"
        );
        assert_eq!(
            env_vars.iter().filter(|(key, _)| key == "GROK_HOME").count(),
            1,
            "expected GROK_HOME to be replaced once, got env_vars={env_vars:?}"
        );
        assert!(
            env_vars.iter().any(|(key, value)| key == "GROK_HOME" && value == &grok_home),
            "expected GROK_HOME={grok_home}, got env_vars={env_vars:?}"
        );
        assert!(
            env_vars.iter().any(|(key, value)| {
                key == "GROK_CLI_CHAT_PROXY_BASE_URL" && value == "http://127.0.0.1:43827/v1"
            }),
            "expected Grok proxy env to be forwarded, got env_vars={env_vars:?}"
        );
        assert!(
            env_vars
                .iter()
                .any(|(key, value)| key == "XAI_API_KEY" && value == "xai-test-key"),
            "expected XAI_API_KEY to be forwarded, got env_vars={env_vars:?}"
        );
    }

    #[test]
    fn agent_env_vars_forward_remote_command_exec_socket_to_agent() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let socket = dir.path().join("cmd-exec.sock").to_string_lossy().to_string();

        let env_vars = agent_env_vars_with_session_home_and_passthrough(
            Vec::new(),
            Some(dir.path()),
            vec![("AH_REMOTE_COMMAND_EXEC_SOCKET".to_string(), socket.clone())],
        );

        assert!(
            env_vars
                .iter()
                .any(|(key, value)| key == "AH_REMOTE_COMMAND_EXEC_SOCKET" && value == &socket),
            "expected remote command-exec socket to be forwarded, got env_vars={env_vars:?}"
        );
    }

    #[test]
    fn agent_env_vars_forward_command_trace_rewrite_vars_to_agent() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let session_socket = dir.path().join("session.sock").to_string_lossy().to_string();
        let parent_socket = dir.path().join("parent.sock").to_string_lossy().to_string();
        let ah_path = dir.path().join("ah").to_string_lossy().to_string();

        let env_vars = agent_env_vars_with_session_home_and_passthrough(
            Vec::new(),
            Some(dir.path()),
            vec![
                (
                    "AH_CMDTRACE_SESSION_SOCKET".to_string(),
                    session_socket.clone(),
                ),
                (
                    "AH_CMDTRACE_PARENT_SOCKET".to_string(),
                    parent_socket.clone(),
                ),
                ("AH_CMDTRACE_AH_PATH".to_string(), ah_path.clone()),
                ("AH_CMDTRACE_PASSTHROUGH".to_string(), "1".to_string()),
            ],
        );

        for (key, expected) in [
            ("AH_CMDTRACE_SESSION_SOCKET", session_socket.as_str()),
            ("AH_CMDTRACE_PARENT_SOCKET", parent_socket.as_str()),
            ("AH_CMDTRACE_AH_PATH", ah_path.as_str()),
            ("AH_CMDTRACE_PASSTHROUGH", "1"),
        ] {
            assert!(
                env_vars
                    .iter()
                    .any(|(actual_key, value)| actual_key == key && value == expected),
                "expected {key}={expected:?} to be forwarded, got env_vars={env_vars:?}"
            );
        }
    }

    /// The daemon-client route starts a daemon it does not find with the
    /// hidden `ah daemon serve --daemon-child` (AD-AREQ7) on the PID file it
    /// discovers. Regression: its spawn argv was the bare `ah` executable, so
    /// a client that found no daemon started the interactive dashboard, which
    /// outlived the session in a tmux server of its own and started daemons
    /// itself.
    #[test]
    fn the_daemon_client_route_spawns_daemon_serve_not_a_bare_ah() {
        let options = daemon_route_options();
        let args: Vec<String> = options
            .spawn_args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(3).any(|window| window == ["daemon", "serve", "--daemon-child"]),
            "the spawn runs `ah daemon serve --daemon-child`: {args:?}"
        );
        let pid_file_at = args
            .iter()
            .position(|arg| arg == "--pid-file")
            .unwrap_or_else(|| panic!("the spawn names its PID file: {args:?}"));
        assert_eq!(
            args.get(pid_file_at + 1).map(PathBuf::from),
            Some(options.pid_file_path.clone()),
            "the spawned daemon writes the PID file the client discovers: {args:?}"
        );
        let control_sock_at = args
            .iter()
            .position(|arg| arg == "--control-sock")
            .unwrap_or_else(|| panic!("the spawn names its control socket: {args:?}"));
        assert_eq!(
            args.get(control_sock_at + 1).map(PathBuf::from),
            Some(options.control_sock_path.clone()),
            "the spawned daemon binds the control socket the client connects to: {args:?}"
        );
    }

    /// A recorded launch's client reports to the daemon its launch named
    /// (`AcpClientDaemon`), not to the one its own environment resolves: the
    /// options discover, and would start, exactly that PID file and control
    /// socket. Regression: after `ah agent start` scrubbed `AH_HOME` the
    /// client resolved the default daemon of its `HOME` — in a local task
    /// window the user's real one — and started a second daemon there.
    ///
    /// @tag acp
    /// @tag unit
    /// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
    #[test]
    fn the_daemon_client_route_reports_to_the_daemon_its_launch_named() {
        let launch = AcpClientDaemon {
            pid_file: PathBuf::from("/launch/ah-home/server.pid"),
            control_sock: PathBuf::from("/launch/ah-home/control.sock"),
        };
        let options = daemon_route_options_for(Some(launch.clone()));
        let args: Vec<String> = options
            .spawn_args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            (&options.pid_file_path, &options.control_sock_path),
            (&launch.pid_file, &launch.control_sock),
            "discovery uses the launch's daemon: {args:?}"
        );
        let value_of = |flag: &str| {
            args.iter()
                .position(|arg| arg == flag)
                .and_then(|at| args.get(at + 1))
                .map(PathBuf::from)
        };
        assert_eq!(value_of("--pid-file"), Some(launch.pid_file.clone()));
        assert_eq!(
            value_of("--control-sock"),
            Some(launch.control_sock.clone())
        );

        let own = daemon_route_options_for(None);
        let reference = crate::record::recording_daemon_ensure_options();
        assert_eq!(
            (own.pid_file_path, own.control_sock_path),
            (reference.pid_file_path, reference.control_sock_path),
            "a client no launch named a daemon to keeps the recorder's own discovery"
        );
    }

    /// The ACP agent runs outside the trusted recorder process. Daemon discovery
    /// and persistent-state variables are not agent capabilities, even when the
    /// session has a task-manager socket for recorder-owned event forwarding.
    #[test]
    fn agent_env_vars_do_not_expose_recorder_daemon_discovery_env() {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-tui");
        std::fs::create_dir_all(&log_dir).expect("create ACP client test log directory");
        let log_path = log_dir.join(format!(
            "acp-agent-daemon-env-not-exposed-{}.log",
            uuid::Uuid::new_v4()
        ));
        let session_home = tempfile::tempdir().expect("session home");
        let forbidden = ACP_AGENT_FORBIDDEN_ENV_KEYS;
        let hostile_env = forbidden
            .iter()
            .map(|key| ((*key).to_string(), format!("{key}=must-not-reach-agent")))
            .collect::<Vec<_>>();

        let env_vars = agent_env_vars_with_session_home_and_passthrough(
            hostile_env.clone(),
            Some(session_home.path()),
            hostile_env,
        );
        std::fs::write(&log_path, format!("env_vars={env_vars:#?}\n")).unwrap_or_else(|error| {
            panic!("write ACP client test log {}: {error}", log_path.display())
        });
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        for key in forbidden {
            assert!(
                !ACP_AGENT_ENV_PASSTHROUGH_KEYS.contains(key),
                "{key} must not be eligible for process-environment passthrough"
            );
            assert!(
                env_vars.iter().all(|(actual_key, _)| actual_key != key),
                "untrusted ACP agent must not receive {key}; full log: {} ({} bytes)",
                log_path.display(),
                log_size
            );
        }
        assert!(
            env_vars.iter().any(|(key, value)| {
                key == "HOME" && value == &session_home.path().to_string_lossy()
            }),
            "session HOME must still be isolated; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
    }

    #[test]
    fn non_interactive_waits_for_turn_complete_not_tool_completion() {
        let tool_event = CoreSessionEvent::ToolUse {
            tool_name: "editFile".to_string(),
            tool_args: serde_json::json!({"path": "src/lib.rs"}),
            tool_execution_id: "edit-1".to_string(),
            status: ToolStatus::Completed,
            ts: chrono::Utc::now(),
        };
        assert_eq!(non_interactive_final_status(&tool_event), None);

        let idle_event = CoreSessionEvent::Status {
            status: TaskState::Paused,
            ts: chrono::Utc::now(),
        };
        assert_eq!(
            non_interactive_final_status(&idle_event),
            Some(TaskState::Completed)
        );

        let failure_event = CoreSessionEvent::Status {
            status: TaskState::Failed,
            ts: chrono::Utc::now(),
        };
        assert_eq!(
            non_interactive_final_status(&failure_event),
            Some(TaskState::Failed)
        );

        let cancelled_event = CoreSessionEvent::Status {
            status: TaskState::Cancelled,
            ts: chrono::Utc::now(),
        };
        assert_eq!(
            non_interactive_final_status(&cancelled_event),
            Some(TaskState::Cancelled)
        );

        let running_event = CoreSessionEvent::Status {
            status: TaskState::Running,
            ts: chrono::Utc::now(),
        };
        assert_eq!(non_interactive_final_status(&running_event), None);
    }
}
