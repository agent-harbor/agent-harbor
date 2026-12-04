// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Agent Session Management
//!
//! This module implements the `AcpAgentSession` component, which manages an
//! ACP-speaking agent subprocess and implements the `AgentActivitySource` trait
//! to provide a unified event interface.
//!
//! # Architecture
//!
//! The `AcpAgentSession` orchestrates several components:
//! - **Agent Process**: Spawns and manages the ACP agent subprocess
//! - **Message Rewriter**: Handles ID rewriting for multi-tenant isolation
//! - **Terminal Executor**: Intercepts terminal/create and executes via PassthroughRecorder
//! - **Event Translation**: Converts ACP messages to SessionEvents using ah-acp-bridge
//!
//! # Event Flow
//!
//! 1. Agent stdout → Parse ACP messages
//! 2. Detect terminal/create → Intercept and execute via TerminalExecutor
//! 3. Other ACP messages → Translate to SessionEvents via ah-acp-bridge
//! 4. SessionEvents → Either buffer (pull mode) or forward to sinks (push mode)
//!
//! # Consumption Modes
//!
//! ## Pull Mode (default)
//! ```rust,ignore
//! let mut session = AcpAgentSession::new(session_id, config)?;
//! session.start().await?;
//!
//! loop {
//!     if !session.wait_for_events().await {
//!         break; // Session ended
//!     }
//!     while let Some(event) = session.poll_event() {
//!         // Process event
//!     }
//! }
//! ```
//!
//! ## Push Mode (with sinks)
//! ```rust,ignore
//! let mut session = AcpAgentSession::new(session_id, config)?;
//! session.attach_sink(Box::new(my_sink));
//! session.start().await?;
//! session.run_until_ended().await?;
//! ```

use ah_config_types::sandbox::SandboxConfig;
use ah_core::task_manager::{OutputStats, SessionEvent};
use ah_domain_types::{AcpLaunchCommand, AgentActivitySink, AgentActivitySource, SessionState};
use ah_running_agent::CommandRedirect;
use anyhow::{Context, Result};
use chrono::Utc;
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::process::Child;
use tokio::sync::{Mutex, Notify, broadcast};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, error, info, warn};

use crate::agent_init::{AgentInitConfig, spawn_and_initialize};
use crate::message_rewriter::MessageRewriter;
use crate::paths::default_session_socket_dir;
use crate::session_entry::UnifiedSessionEntry;
use crate::shared_process::SharedAgentProcess;
use crate::terminal_executor::TerminalCommandExecutor;
use crate::terminal_interceptor::intercept_terminal_create;

/// Maximum time allowed for each standalone ACP startup exchange.
///
/// ACP agents are external processes and may start browser/device login flows or
/// otherwise stop answering. Bounding initialize, authenticate, and session/new
/// independently keeps one bad handshake from pinning an AH task indefinitely.
/// Supported real-agent paths already use a 120-second startup/watchdog budget;
/// leave an additional minute for process scheduling and provider-adapter setup
/// when a development host is compiling or running another test shard.
const ACP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(180);

const OPENAI_API_KEY_ENV: &[&str] = &["OPENAI_API_KEY"];
const CODEX_API_KEY_ENV: &[&str] = &["CODEX_API_KEY"];
const HEADLESS_AUTH_METHODS: &[(&str, &[&str])] = &[
    ("openai-api-key", OPENAI_API_KEY_ENV),
    ("codex-api-key", CODEX_API_KEY_ENV),
];

/// Type alias for the collection of event sinks.
/// This simplifies the complex nested type used for push-mode event delivery.
type SinkList = Arc<Mutex<Vec<Box<dyn AgentActivitySink<SessionEvent>>>>>;
/// Model selection is a handshake, not a fire-and-forget notification.
type PendingModelRequests =
    Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<std::result::Result<(), String>>>>>;

fn resolve_acp_file_path(workspace_dir: &Option<PathBuf>, path_str: &str) -> PathBuf {
    let path = std::path::Path::new(path_str);
    if path.is_relative() {
        workspace_dir
            .as_ref()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"))
            .join(path)
    } else {
        path.to_path_buf()
    }
}

/// ACP's `$/cancel_request` answer: the turn was cancelled, not failed.
const ACP_REQUEST_CANCELLED: i64 = -32800;

/// Whether a failed prompt only ends the turn of an interactive session.
///
/// Decided from structured fields first: ACP's request-cancelled code, or the
/// categorical `data.errorKind` the Claude bridge forwards from the Claude
/// Agent SDK (`rate_limit`, `server_error`). Message text is never trusted to
/// make an error retryable ("205429 tokens" is not an HTTP 429), so unknown
/// failures stay terminal. A usage limit is terminal even when the SDK files it
/// under `rate_limit`: its reset is hours or days away, and the session must
/// end with that message as its failure reason rather than wait unreported.
/// The SDK carries no structured field that tells the two apart, so a usage
/// limit is recognised by [`usage_limit_message`].
fn retryable_prompt_error(value: &Value) -> bool {
    let Some(error) = value.get("error") else {
        return false;
    };
    if error.get("code").and_then(Value::as_i64) == Some(ACP_REQUEST_CANCELLED) {
        return true;
    }
    let transient = matches!(
        error.pointer("/data/errorKind").and_then(Value::as_str),
        Some("rate_limit" | "server_error")
    );
    transient && usage_limit_message(value).is_none()
}

/// How a usage-limit message begins, after the wrappers stripped by
/// [`usage_limit_message`].
///
/// Claude Code recognises its own usage-limit notices by prefix; these are the
/// rejection entries of that list in the CLI bundled with claude-agent-acp
/// 0.52.0 (its warning entries — "You're close to", "Now using usage credits"
/// — never fail a request). "You've hit your" also opens every Codex
/// `UsageLimitReachedError` (`codex-rs/protocol/src/error.rs`). The transient
/// throttle, "Server is temporarily limiting requests (not your usage limit)",
/// begins with none of them.
const USAGE_LIMIT_PREFIXES: &[&str] = &[
    "You've hit your",
    "You've reached your",
    "You've used",
    "You're out of usage credits",
    "You're out of extra usage",
    "Your org is out of usage",
    "Your seat type doesn't include usage",
    "Your seat type doesn't include extra usage",
    "This service is disabled for your org",
    "Your usage allocation has been disabled by your admin",
    "Your group's usage limit is set to $0",
    "Usage credits required for 1M context",
];

/// The provider's usage-limit message carried by a failed prompt response, or
/// `None` when the failure is not a usage limit.
///
/// The Claude bridge reports a failed turn as
/// `RequestError.internalError({errorKind}, result)`, whose message is
/// `Internal error: <result>`; Claude Code prefixes API failures with
/// `API Error: `. Both wrappers are stripped and the remainder must begin with
/// one of [`USAGE_LIMIT_PREFIXES`], or be a "<model> requires usage credits"
/// notice, whose model name varies by release.
fn usage_limit_message(value: &Value) -> Option<&str> {
    usage_limit_text(value.pointer("/error/message")?.as_str()?)
}

/// The provider's usage-limit notice in `message`, without the wrappers that
/// carry it, or `None` when `message` is not one.
///
/// Strips `Internal error: ` (the Claude bridge) and `API Error: ` (Claude
/// Code), and — for a line read from an agent's terminal output rather than an
/// ACP error — `ERROR: ` (`codex exec`'s error line) and `Error: `; what is
/// left must begin with one of [`USAGE_LIMIT_PREFIXES`] or be a "<model>
/// requires usage credits" notice. Shared with the detached settlement, which
/// names a usage limit as the cause of a failed session
/// (`specs/Sub-Session-Reporting.md` § "How the result reaches the parent").
#[must_use]
pub fn usage_limit_text(message: &str) -> Option<&str> {
    let mut message = message.trim();
    for wrapper in ["ERROR: ", "Error: ", "Internal error: ", "API Error: "] {
        message = message.strip_prefix(wrapper).unwrap_or(message);
    }
    let first_sentence = message.split(['.', '\u{b7}']).next().unwrap_or_default();
    (USAGE_LIMIT_PREFIXES.iter().any(|prefix| message.starts_with(prefix))
        || first_sentence.trim_end().ends_with(" requires usage credits"))
    .then_some(message)
}

/// The failure reason a failed prompt settles the session with. A usage limit
/// is named as one, with the provider's text (which carries the reset time
/// when the provider gives one); any other failure keeps its JSON-RPC summary.
fn prompt_failure_reason(value: &Value) -> String {
    if let Some(limit) = usage_limit_message(value) {
        return format!("Usage limit reached: {limit}");
    }
    value
        .get("error")
        .filter(|error| !error.is_null())
        .and_then(|_| jsonrpc_error_summary(value))
        .unwrap_or_else(|| "agent reported a failed turn".into())
}

fn jsonrpc_error_summary(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    let message = error.get("message").and_then(|v| v.as_str()).unwrap_or("unknown error");
    let data = error.get("data").map(Value::to_string);

    Some(match data {
        Some(data) => format!("{message}: {data}"),
        None => message.to_string(),
    })
}

fn is_auth_required_error(value: &Value) -> bool {
    value.pointer("/error/code").and_then(Value::as_i64) == Some(-32000)
}

/// Select an ACP authentication method that is safe to invoke unattended.
///
/// ACP v1 authentication methods are agent-owned operations. The stable schema
/// does not say whether a method is interactive, and real agents advertise
/// browser/device/terminal login methods through the same list as API-key
/// methods. Therefore AH only invokes method IDs with a documented headless
/// credential contract, and only when the corresponding credential is present.
/// Unknown methods are left to pre-provisioned agent state; `session/new` then
/// succeeds or returns ACP's standard `auth_required` error.
fn select_headless_auth_method(
    auth_methods: &[Value],
    mut has_credential: impl FnMut(&str) -> bool,
) -> Option<&str> {
    HEADLESS_AUTH_METHODS.iter().find_map(|(method_id, credential_keys)| {
        let advertised_id = auth_methods
            .iter()
            .filter_map(|method| method.get("id").and_then(Value::as_str))
            .find(|advertised_id| advertised_id == method_id)?;

        credential_keys.iter().any(|key| has_credential(key)).then_some(advertised_id)
    })
}

fn agent_environment_has_credential(agent_env: &[(String, String)], key: &str) -> bool {
    if let Some((_, value)) = agent_env.iter().rev().find(|(candidate, _)| candidate == key) {
        return !value.is_empty();
    }

    std::env::var_os(key).is_some_and(|value| !value.is_empty())
}

fn write_acp_text_file(
    workspace_dir: &Option<PathBuf>,
    path_str: &str,
    content: &str,
) -> std::io::Result<PathBuf> {
    let full_path = resolve_acp_file_path(workspace_dir, path_str);
    if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&full_path, content)?;
    Ok(full_path)
}

/// Create a Claude Code `PreToolUse` hook that rewrites Bash tool commands into
/// the passthrough recorder path before Claude executes them.
///
/// This is the reliable interception point for hardened Claude Code builds that
/// do not load the command-trace dylib and do not necessarily invoke `$SHELL`
/// for Bash tool execution.
fn write_claude_remote_bash_hook(
    dir: &std::path::Path,
    session_id: &str,
) -> std::io::Result<PathBuf> {
    let safe_session_id = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    let hook_path = dir.join(format!(
        "ah-claude-remote-bash-hook-{}-{}.js",
        std::process::id(),
        safe_session_id
    ));
    let script = r#"#!/usr/bin/env node
const fs = require("fs");

function shQuote(value) {
  return "'" + String(value).replace(/'/g, "'\\''") + "'";
}

let input = {};
try {
  const raw = fs.readFileSync(0, "utf8");
  input = raw.trim() ? JSON.parse(raw) : {};
} catch {
  process.exit(0);
}

if (input.hook_event_name !== "PreToolUse" || input.tool_name !== "Bash") {
  process.exit(0);
}

const toolInput = input.tool_input && typeof input.tool_input === "object" ? input.tool_input : {};
const command = typeof toolInput.command === "string" ? toolInput.command : "";
const ah = process.env.AH_CMDTRACE_AH_PATH || "";
const sessionSocket = process.env.AH_CMDTRACE_SESSION_SOCKET || "";
if (!command.trim() || !ah || !sessionSocket) {
  process.exit(0);
}

const realShell = process.env.AH_CMDTRACE_REAL_SHELL || "/bin/sh";
const routedCommand = [
  shQuote(ah),
  "agent",
  "record",
  "--headless",
  "--passthrough",
  "--session-socket",
  shQuote(sessionSocket),
  "--",
  shQuote(realShell),
  "-c",
  shQuote(command),
].join(" ");

process.stdout.write(JSON.stringify({
  continue: true,
  hookSpecificOutput: {
    hookEventName: "PreToolUse",
    updatedInput: {
      ...toolInput,
      command: routedCommand,
    },
  },
}));
"#;
    std::fs::write(&hook_path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(hook_path)
}

// Remote command-exec socket resolution now lives in
// `terminal_executor::resolve_remote_command_exec_socket`, which gives a
// session-held `CommandRedirect` precedence over the legacy
// `AH_REMOTE_COMMAND_EXEC_SOCKET` env var (the M3 selection hook set by an
// `ah ssh` / `ah task --remote` in-place `RemoteSession`).
//
// SSH-Remote-Sessions M12 — fs-write/fs-read routing: the ACP `fs/*` handlers
// run **in the ACP client process** (`ah agent start` → this crate), which does
// NOT carry the AgentHarborFS interpose `LD_PRELOAD` shim — the shim is forwarded only
// to the third-party *agent* subprocess (via `--agent-flags`), never to this
// writer. So a bare `std::fs::write`/`read` here always lands on the LOCAL disk,
// even in a remote session. We therefore route file ops to the REMOTE
// command-exec service (the same leg ACP `terminal/create` routes through),
// which lands them on the same filesystem view the agent's commands act on: the
// real remote disk in in-place mode (provable by an independent SSH probe), or
// the shared FsCore overlay in provisioned mode.

/// Encode bytes as standard (RFC 4648) base64 — a tiny dependency-free encoder so
/// arbitrary file content travels safely inside an argv-embedded shell command
/// (base64's alphabet `A–Z a–z 0–9 + / =` needs no shell quoting).
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Single-quote a string for safe embedding in a POSIX `sh -c` command.
fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Decode standard base64 (ignoring any non-alphabet bytes, e.g. the CR/LF a PTY
/// inserts into the captured command output). Returns the decoded bytes.
fn base64_decode(input: &str) -> Vec<u8> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let symbols: Vec<u8> = input.bytes().filter_map(val).collect();
    let mut out = Vec::with_capacity(symbols.len() / 4 * 3);
    for chunk in symbols.chunks(4) {
        if chunk.len() < 2 {
            break;
        }
        let n = (chunk[0] as u32) << 18
            | (chunk[1] as u32) << 12
            | (*chunk.get(2).unwrap_or(&0) as u32) << 6
            | (*chunk.get(3).unwrap_or(&0) as u32);
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    out
}

/// Read `path` from the REMOTE host via the command-exec service, returning its
/// contents as a string (lossy for non-UTF-8). Missing files yield an empty
/// string, matching the local handler's best-effort behavior. The file is
/// base64-encoded on the remote (`base64 -w0`) so binary content survives the
/// PTY transport, then decoded here.
async fn read_remote_text_file(socket: &std::path::Path, path_str: &str) -> Result<String> {
    let qpath = sh_single_quote(path_str);
    // `-w0` keeps the encoding on a single line; the `|| true` keeps a missing
    // file from failing the command (we surface empty content, like the local
    // handler). Some `base64` builds spell the flag `--wrap=0`; fall back.
    let script = format!("base64 -w0 {qpath} 2>/dev/null || base64 {qpath} 2>/dev/null || true");
    let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    run_remote_exec(
        socket,
        vec!["-c".to_string(), script],
        Some(output_buffer.clone()),
    )
    .await
    .context("remote fs/read command")?;
    let raw = output_buffer.lock().ok().map(|b| b.clone()).unwrap_or_default();
    let encoded = String::from_utf8_lossy(&raw);
    let bytes = base64_decode(&encoded);
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Write `content` to `path` on the REMOTE host via the command-exec service.
///
/// The path is forwarded VERBATIM (relative paths resolve against the
/// command-exec child's cwd — the session `--workdir` — exactly as the agent's
/// `terminal/create` commands do; absolute paths are honored as-is). Content is
/// base64-embedded in the command so any bytes survive transport.
async fn write_remote_text_file(
    socket: &std::path::Path,
    path_str: &str,
    content: &str,
) -> Result<()> {
    let b64 = base64_encode(content.as_bytes());
    let qpath = sh_single_quote(path_str);
    // `mkdir -p` the parent so nested writes match the local handler's
    // create_dir_all behavior. `dirname` is POSIX; the parent of a bare
    // filename is `.` (the workdir), which mkdir -p accepts.
    let script =
        format!("set -e; mkdir -p \"$(dirname {qpath})\"; printf %s '{b64}' | base64 -d > {qpath}");
    let code = run_remote_exec(socket, vec!["-c".to_string(), script], None)
        .await
        .context("remote fs/write command")?;
    if code != Some(0) {
        anyhow::bail!("remote fs/write of {} exited with {:?}", path_str, code);
    }
    Ok(())
}

/// Run `sh <args…>` on the REMOTE host via the command-exec service and return
/// the child's exit code.
///
/// `PassthroughRecorder` holds non-`Send` internals (a local PTY abstraction even
/// in the remote case), so — exactly like `terminal_executor::create_terminal` —
/// we drive it on a DEDICATED thread with its own current-thread runtime rather
/// than awaiting it directly inside the (multi-thread) ACP message loop, whose
/// task future must stay `Send`.
async fn run_remote_exec(
    socket: &std::path::Path,
    sh_args: Vec<String>,
    output_buffer: Option<Arc<std::sync::Mutex<Vec<u8>>>>,
) -> Result<Option<u32>> {
    let socket = socket.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("build runtime for remote command-exec")?;
        rt.block_on(async move {
            let config = ah_recorder::passthrough_recorder::PassthroughRecorderConfig {
                command: "sh".to_string(),
                args: sh_args,
                pty_cols: 80,
                pty_rows: 24,
                session_socket_grace_period_ms: 0,
                output_buffer,
                ..Default::default()
            };
            // Cross-platform IPC connect (Unix socket on unix, named pipe on
            // Windows) — `tokio::net::UnixStream` is unix-only and would fail to
            // resolve on the Windows target.
            let stream = ah_ipc::connect(&socket).await.with_context(|| {
                format!("connect remote command-exec socket {}", socket.display())
            })?;
            let mut recorder =
                ah_recorder::passthrough_recorder::PassthroughRecorder::from_remote_command_exec(
                    stream, config,
                )
                .await
                .context("start remote command-exec recorder")?;
            let result = recorder.run().await.context("run remote command-exec")?;
            Ok::<Option<u32>, anyhow::Error>(result.exit_status.code)
        })
    })
    .await
    .context("join remote command-exec thread")?
}

/// Set on a resumed launch of a generic ACP agent: the agent's own session
/// id, which the session opens with `session/load` instead of `session/new`
/// (`specs/REST-Service/API.md` § Send Prompt to Existing Session, the
/// proposed amendment of 2026-12-02).
pub const ACP_LOAD_SESSION_ENV: &str = "AH_ACP_LOAD_SESSION";

/// Configuration for an ACP agent session.
#[derive(Debug, Clone)]
pub struct AcpSessionConfig {
    /// Command + args to spawn the ACP agent subprocess
    pub agent_command: AcpLaunchCommand,

    /// Working directory for the agent and terminal commands
    pub workspace_dir: Option<PathBuf>,

    /// Directory for session socket files (for terminal/create interception)
    pub session_socket_dir: PathBuf,

    /// Sandbox configuration for terminal commands (None = no sandbox)
    pub sandbox_config: Option<SandboxConfig>,

    /// Initial prompt to send after session creation (optional)
    pub initial_prompt: Option<String>,

    /// Protocol version to use for ACP initialization
    pub protocol_version: u64,

    /// PTY configuration for terminal commands
    pub pty_cols: u16,
    pub pty_rows: u16,

    /// Grace period for session sockets after command completion
    pub session_socket_grace_period_ms: u64,

    /// Maximum messages to keep in backlog for late joiners (0 = disabled)
    pub backlog_size: usize,

    /// Maximum translated events to cache (0 = disabled)
    pub event_cache_size: usize,

    /// Optional path to task manager socket for direct event forwarding
    /// When specified, SessionEvents will be forwarded to this socket for
    /// integration with LocalTaskManager or RestTaskManager
    pub task_manager_socket: Option<PathBuf>,

    /// Optional environment variables to pass to the agent subprocess.
    /// Used for command tracing and other platform integrations.
    pub agent_env_vars: Vec<(String, String)>,
}

impl Default for AcpSessionConfig {
    fn default() -> Self {
        Self {
            agent_command: AcpLaunchCommand::from_command_string("mock-agent")
                .expect("default command"),
            workspace_dir: None,
            session_socket_dir: default_session_socket_dir(),
            sandbox_config: None,
            initial_prompt: None,
            protocol_version: 1,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,
            event_cache_size: 0,
            task_manager_socket: None,
            agent_env_vars: Vec::new(),
        }
    }
}

/// Handle to the agent subprocess and its stdin/stdout.
struct AgentProcessHandle {
    child: Child,
    stdin_writer: FramedWrite<tokio::process::ChildStdin, LinesCodec>,
    /// Process group created for this standalone ACP launch.
    ///
    /// ACP distributions commonly start through wrappers which may exit or
    /// reparent their payload. Keeping the group ID independently of the
    /// direct `Child` lets cleanup reach every process which still owns the
    /// protocol pipes.
    #[cfg(unix)]
    process_group_id: Option<libc::pid_t>,
    /// The group's registration for retirement when this process is told to
    /// terminate (`crate::agent_process_group`), held as long as the handle.
    #[cfg(unix)]
    _process_group: Option<crate::agent_process_group::ProcessGroupRegistration>,
}

impl AgentProcessHandle {
    /// Build a handle for an ACP process launched in its own process group.
    fn with_dedicated_process_group(
        child: Child,
        stdin_writer: FramedWrite<tokio::process::ChildStdin, LinesCodec>,
        #[cfg(unix)] process_group: crate::agent_process_group::ProcessGroupRegistration,
    ) -> Self {
        Self {
            child,
            stdin_writer,
            #[cfg(unix)]
            process_group_id: Some(process_group.group_id()),
            #[cfg(unix)]
            _process_group: Some(process_group),
        }
    }

    /// Build a handle for a test helper which was not isolated into a process group.
    #[cfg(test)]
    fn without_process_group(
        child: Child,
        stdin_writer: FramedWrite<tokio::process::ChildStdin, LinesCodec>,
    ) -> Self {
        Self {
            child,
            stdin_writer,
            #[cfg(unix)]
            process_group_id: None,
            #[cfg(unix)]
            _process_group: None,
        }
    }

    /// Start terminating the complete ACP process tree.
    fn start_kill_tree(&mut self) -> std::io::Result<()> {
        #[cfg(unix)]
        if let Some(process_group_id) = self.process_group_id {
            // A negative PID addresses the process group. This remains valid
            // after an intermediate wrapper exits while its payload survives.
            let result = unsafe { libc::kill(-process_group_id, libc::SIGKILL) };
            if result == 0 {
                return Ok(());
            }

            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(error);
        }

        self.child.start_kill()
    }

    /// Terminate the complete ACP process tree and reap the direct child.
    async fn kill_tree(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if let Err(error) = self.start_kill_tree() {
            // Still try the direct child when group signalling fails, then
            // report whichever cleanup error is actionable.
            self.child.start_kill().map_err(|direct_error| {
                std::io::Error::new(
                    direct_error.kind(),
                    format!(
                        "failed to kill ACP process group ({error}) or direct child ({direct_error})"
                    ),
                )
            })?;
        }
        self.child.wait().await
    }
}

/// A handle dropped while its agent still runs (an early return, a dropped
/// session) takes the agent's whole group with it. `kill_on_drop` reaches
/// only the direct child, and a wrapper's payload would run on in the group.
#[cfg(unix)]
impl Drop for AgentProcessHandle {
    fn drop(&mut self) {
        // `Child::id` is known until the leader is reaped, and an unreaped
        // leader keeps the group's ID from naming any other group. A reaped
        // leader's group was already cleaned up by whoever reaped it.
        if let (Some(group), Some(_)) = (self.process_group_id, self.child.id()) {
            // SAFETY: a signal to the group of this process's unreaped child.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }
}

fn record_turn_end_termination(
    result: std::io::Result<()>,
    turn_end_terminated: &AtomicBool,
) -> std::io::Result<()> {
    result?;
    turn_end_terminated.store(true, Ordering::Release);
    Ok(())
}

/// Handle to a shared process stdout receiver (for process pooling mode).
struct SharedProcessHandle {
    stdout_receiver: tokio::sync::mpsc::Receiver<String>,
}

/// An ACP agent session.
///
/// This type manages an ACP-speaking agent subprocess and implements
/// `AgentActivitySource` to provide a unified event interface.
///
/// # Internal Architecture
///
/// - Event buffering for pull mode (when no sinks attached)
/// - Event forwarding for push mode (when sinks are attached)
/// - Message rewriting for ID isolation (via UnifiedSessionEntry)
/// - Terminal command interception and execution (via UnifiedSessionEntry)
/// - ACP protocol handling and event translation
/// - Broadcast mode for multi-client access point scenarios (via UnifiedSessionEntry)
pub struct AcpAgentSession {
    /// Unified session entry (shared state with Access Point architecture)
    entry: UnifiedSessionEntry,

    /// Session configuration
    config: AcpSessionConfig,

    /// Monotonic request id generator for JSON-RPC requests we originate.
    next_request_id: AtomicU64,

    /// Event buffer for pull mode (when no sinks attached)
    event_buffer: Arc<Mutex<VecDeque<SessionEvent>>>,

    /// Attached sinks for push mode
    sinks: SinkList,

    /// Agent subprocess handle (Some when running in standalone mode)
    agent_process: Arc<Mutex<Option<AgentProcessHandle>>>,

    /// Shared process stdout receiver (Some when running in shared mode)
    shared_stdout_receiver: Arc<Mutex<Option<SharedProcessHandle>>>,

    /// Notifier for wait_for_events()
    event_notify: Arc<Notify>,

    /// Tracks outstanding session/prompt request IDs so responses can drive
    /// turn-completion status updates even when stopReason is omitted.
    pending_prompt_request_ids: Arc<Mutex<HashSet<String>>>,
    pending_model_requests: PendingModelRequests,
    turn_failure: Arc<Mutex<Option<String>>>,
    initial_model: Option<String>,
    initial_model_is_pinned: bool,
    selected_model: Option<String>,
    model_config_id: Option<String>,

    /// Whether the session has ended
    ended: Arc<Mutex<bool>>,

    /// Shared agent process (when using process pooling)
    /// When Some, this session shares a process with other sessions
    /// When None, this session owns its own subprocess (current behavior)
    shared_process: Option<Arc<SharedAgentProcess>>,

    /// Whether a completed prompt turn should terminate this standalone
    /// process. Interactive owners leave this disabled and explicitly stop the
    /// session when their prompt lease ends; one-turn CLI owners enable it.
    terminate_after_turn: Arc<AtomicBool>,

    /// Session-held command redirect. Shared (same `Arc`) with the session's
    /// [`TerminalCommandExecutor`] so that `set_command_redirect` steers both
    /// the agent's `terminal/create` routing and the ACP `fs/*` handlers.
    ///
    /// Defaults to [`CommandRedirect::Local`], in which case the legacy
    /// `AH_REMOTE_COMMAND_EXEC_SOCKET` env var remains the transport/fallback —
    /// so an unset redirect leaves today's behavior unchanged.
    command_redirect: Arc<std::sync::Mutex<CommandRedirect>>,

    /// SSH-Remote-Sessions per-command allowlist SERVICE (M20). When `Some`, this
    /// session owns an in-process, server-owned allowlist: a small unix-socket
    /// `CommandTraceServer` (bound to `AH_CMDTRACE_ALLOWLIST_SOCKET`, exported to
    /// the agent) answers the agent shim's atomic `AllowlistMatchConsume` RPCs with
    /// consume-on-match. The ACP client (this process) is an in-process writer of
    /// the SAME shared allowlist: it inserts each declared tool command (learned
    /// from `session/update` `tool_call`) BEFORE the agent self-execs it. Holding
    /// the service here keeps its socket server task alive for the session (dropped
    /// on session teardown). `None` when allowlist mode is off or the service could
    /// not be started (routing then fails safe to Local, matching the shim's
    /// no-match-runs-local semantics). This is the SOLE allowlist transport (the
    /// legacy `AH_CMDTRACE_ALLOWLIST_FILE` file transport was retired in M20).
    /// @spec specs/Proxy-Driven-Command-Routing.md
    allowlist_service: Arc<Option<AllowlistService>>,

    /// What the agent declared in its `initialize` response's
    /// `agentCapabilities` (`loadSession`, `sessionCapabilities`, …).
    ///
    /// `None` until a standalone [`Self::start`] has completed the handshake,
    /// and always `None` for a shared-process session, whose handshake the
    /// pool performed.
    agent_capabilities: Option<crate::agent_init::AcpAgentCapabilities>,
}

/// The session-owned allowlist service: the shared authoritative allowlist plus
/// a shutdown guard that stops the socket server task when the session (and all
/// its clones) drop. See [`AcpAgentSession::allowlist_service`].
struct AllowlistService {
    /// The authoritative allowlist, shared with the socket server task. The ACP
    /// client inserts into this in-process; the shim consumes from it via RPC.
    allowlist: ah_command_trace_server::SharedAllowlist,
    /// Dropping this sender signals the `CommandTraceServer::run` task to stop
    /// (its shutdown receiver observes the closed channel), tearing down the
    /// socket when the session ends.
    _shutdown: tokio::sync::oneshot::Sender<()>,
    /// Keeps the socket's temp directory alive for the session (a short path,
    /// avoiding the unix-socket path-length limit); removed on drop.
    _dir: tempfile::TempDir,
}

impl AcpAgentSession {
    /// Create a new ACP agent session.
    ///
    /// The session is created in the `Created` state. Call `start()` to spawn
    /// the agent subprocess and perform ACP initialization.
    ///
    /// # Arguments
    ///
    /// * `session_id` - Unique identifier for this session
    /// * `config` - Session configuration
    ///
    /// # Returns
    ///
    /// A new `AcpAgentSession` instance ready to be started.
    pub fn new(session_id: String, config: AcpSessionConfig) -> Result<Self> {
        // Create unified session entry with builder
        let entry = UnifiedSessionEntry::builder(&session_id)
            .workspace_dir(config.workspace_dir.clone())
            .session_socket_dir(config.session_socket_dir.clone())
            .sandbox_config(config.sandbox_config.clone())
            .max_backlog(config.backlog_size)
            .max_events(config.event_cache_size)
            .pty_cols(config.pty_cols)
            .pty_rows(config.pty_rows)
            .session_socket_grace_period(Duration::from_millis(
                config.session_socket_grace_period_ms,
            ))
            .initial_state(SessionState::Created)
            .build();

        // Share the redirect slot with the terminal executor so `set_command_redirect`
        // steers command routing and the fs/* handlers from a single source of truth.
        // The executor was just created and is uncontended, so `try_lock` succeeds.
        let command_redirect = entry
            .executor()
            .try_lock()
            .expect("freshly-built terminal executor is uncontended")
            .command_redirect_handle();

        Ok(Self {
            entry,
            config,
            next_request_id: AtomicU64::new(3),
            event_buffer: Arc::new(Mutex::new(VecDeque::new())),
            sinks: Arc::new(Mutex::new(Vec::new())),
            agent_process: Arc::new(Mutex::new(None)),
            shared_stdout_receiver: Arc::new(Mutex::new(None)),
            event_notify: Arc::new(Notify::new()),
            pending_prompt_request_ids: Arc::new(Mutex::new(HashSet::new())),
            pending_model_requests: Arc::new(Mutex::new(HashMap::new())),
            turn_failure: Arc::new(Mutex::new(None)),
            initial_model: None,
            initial_model_is_pinned: false,
            selected_model: None,
            model_config_id: None,
            ended: Arc::new(Mutex::new(false)),
            shared_process: None,
            terminate_after_turn: Arc::new(AtomicBool::new(false)),
            command_redirect,
            allowlist_service: Arc::new(None),
            agent_capabilities: None,
        })
    }

    /// Create a new AcpAgentSession that uses a shared process.
    ///
    /// This constructor is used when the session should share an agent process
    /// with other sessions (process pooling mode). The shared process handles
    /// message routing and lifecycle management.
    ///
    /// # Arguments
    /// * `session_id` - Unique identifier for this session
    /// * `config` - Session configuration
    /// * `shared_process` - Reference to the shared agent process
    /// * `stdout_receiver` - Channel to receive routed messages from the shared process
    ///
    /// # Returns
    /// A new AcpAgentSession in shared process mode
    pub fn new_with_shared_process(
        session_id: String,
        config: AcpSessionConfig,
        shared_process: Arc<SharedAgentProcess>,
        stdout_receiver: tokio::sync::mpsc::Receiver<String>,
    ) -> Result<Self> {
        // Create unified session entry with builder
        let entry = UnifiedSessionEntry::builder(&session_id)
            .workspace_dir(config.workspace_dir.clone())
            .session_socket_dir(config.session_socket_dir.clone())
            .sandbox_config(config.sandbox_config.clone())
            .max_backlog(config.backlog_size)
            .max_events(config.event_cache_size)
            .pty_cols(config.pty_cols)
            .pty_rows(config.pty_rows)
            .session_socket_grace_period(Duration::from_millis(
                config.session_socket_grace_period_ms,
            ))
            .initial_state(SessionState::Created)
            .build();

        // Register this session with the shared process
        let session_id_clone = session_id.clone();
        let shared_process_clone = shared_process.clone();
        tokio::spawn(async move {
            shared_process_clone.add_session(session_id_clone).await;
        });

        // Share the redirect slot with the terminal executor (freshly built,
        // uncontended) so `set_command_redirect` and the fs/* handlers agree.
        let command_redirect = entry
            .executor()
            .try_lock()
            .expect("freshly-built terminal executor is uncontended")
            .command_redirect_handle();

        Ok(Self {
            entry,
            config,
            next_request_id: AtomicU64::new(3),
            event_buffer: Arc::new(Mutex::new(VecDeque::new())),
            sinks: Arc::new(Mutex::new(Vec::new())),
            agent_process: Arc::new(Mutex::new(None)),
            shared_stdout_receiver: Arc::new(Mutex::new(Some(SharedProcessHandle {
                stdout_receiver,
            }))),
            event_notify: Arc::new(Notify::new()),
            pending_prompt_request_ids: Arc::new(Mutex::new(HashSet::new())),
            pending_model_requests: Arc::new(Mutex::new(HashMap::new())),
            turn_failure: Arc::new(Mutex::new(None)),
            initial_model: None,
            initial_model_is_pinned: false,
            selected_model: None,
            model_config_id: None,
            ended: Arc::new(Mutex::new(false)),
            shared_process: Some(shared_process),
            terminate_after_turn: Arc::new(AtomicBool::new(false)),
            command_redirect,
            allowlist_service: Arc::new(None),
            agent_capabilities: None,
        })
    }

    /// The capabilities the agent declared in its `initialize` response.
    ///
    /// `None` before a standalone [`Self::start`] completes, and for a
    /// shared-process session. A capability the agent did not advertise may
    /// still be served (goose serves `session/fork` unadvertised), so a fork
    /// mechanism is chosen with [`crate::agent_fork::select_fork_mechanism`],
    /// which probes as well.
    pub fn agent_capabilities(&self) -> Option<&crate::agent_init::AcpAgentCapabilities> {
        self.agent_capabilities.as_ref()
    }

    /// Check if this session uses a shared process
    pub fn is_shared_process(&self) -> bool {
        self.shared_process.is_some()
    }

    /// Declare where this session's intercepted commands / file ops must run.
    ///
    /// Steers the shared redirect slot that both the terminal executor
    /// (`terminal/create`) and the ACP `fs/*` handlers consult. Passing
    /// [`CommandRedirect::Local`] restores the legacy env-var fallback.
    pub fn set_command_redirect(&self, redirect: CommandRedirect) {
        if let Ok(mut guard) = self.command_redirect.lock() {
            *guard = redirect;
        }
    }

    /// Select a model after the handshake and before the initial prompt.
    pub fn set_initial_model(&mut self, model: Option<String>) {
        self.initial_model = model;
    }

    /// Mark the initial model as one Agent Harbor pinned itself (the
    /// remote-proxy OpenCode exception of `specs/Model-Selection.md`), not one
    /// the user requested. A bridge without model selection then keeps its own
    /// choice; a requested model must always be acknowledged or rejected visibly.
    pub fn set_initial_model_is_pinned(&mut self, is_pinned: bool) {
        self.initial_model_is_pinned = is_pinned;
    }

    async fn configure_initial_model(&mut self) -> Result<()> {
        if let Some(model) = self.initial_model.clone() {
            if let Err(error) = self.set_model(&model).await {
                let message = format!("{error:#}");
                if self.initial_model_is_pinned && message.contains("-32601") {
                    warn!(%message, "ACP bridge has no model selection method; retaining native selection");
                    self.initial_model = None;
                    self.emit_selected_model().await;
                    return Ok(());
                }
                *self.turn_failure.lock().await = Some(message.clone());
                Self::emit_event_static(
                    SessionEvent::Log {
                        level: ah_domain_types::LogLevel::Error,
                        message,
                        tool_execution_id: None,
                        ts: Utc::now(),
                    },
                    &self.event_buffer,
                    &self.sinks,
                    &self.event_notify,
                    self.entry.session_id(),
                )
                .await;
                Self::emit_event_static(
                    SessionEvent::Status {
                        status: ah_domain_types::TaskState::Failed,
                        ts: Utc::now(),
                    },
                    &self.event_buffer,
                    &self.sinks,
                    &self.event_notify,
                    self.entry.session_id(),
                )
                .await;
                self.mark_start_failed().await;
                return Err(error);
            }
        } else {
            self.emit_selected_model().await;
        }
        Ok(())
    }

    async fn emit_selected_model(&self) {
        let Some(model) = self.selected_model() else {
            return;
        };
        let event = SessionEvent::Orchestration {
            kind: ah_domain_types::OrchestrationKind::ModelSelected,
            target_session_id: Some(self.entry.session_id().to_owned()),
            description: Some("Agent acknowledged its selected model".into()),
            payload: Some(serde_json::json!({"model": model})),
            ts: Utc::now(),
        };
        self.entry.add_event(event.clone()).await;
        Self::emit_event_static(
            event,
            &self.event_buffer,
            &self.sinks,
            &self.event_notify,
            self.entry.session_id(),
        )
        .await;
    }

    /// Select one-turn process lifetime semantics for the next turn boundary.
    ///
    /// ACP `end_turn` is normally an idle, repromptable state. Direct
    /// non-interactive launchers have no follow-up channel, so they opt into
    /// terminating the owned subprocess after forwarding that turn boundary.
    /// The owner may update this after startup when a reverse prompt source is
    /// established or revoked. Shared processes are never terminated by an
    /// individual session.
    pub fn set_terminate_after_turn(&mut self, terminate_after_turn: bool) {
        self.terminate_after_turn.store(
            terminate_after_turn && self.shared_process.is_none(),
            Ordering::Release,
        );
    }

    /// Resolve the effective remote command-exec socket for this session.
    ///
    /// Precedence: the session-held [`CommandRedirect`] wins when set to
    /// `Remote`; otherwise falls back to the `AH_REMOTE_COMMAND_EXEC_SOCKET`
    /// env var. Returns `None` when neither is active (local execution).
    ///
    /// This is the instance-level analogue of the module's
    /// `remote_command_exec_socket()` free fn and is what proves the fallback
    /// precedence in tests.
    pub fn remote_command_exec_socket(&self) -> Option<PathBuf> {
        crate::terminal_executor::resolve_remote_command_exec_socket(&self.command_redirect)
    }

    /// Start the agent subprocess and perform ACP initialization.
    ///
    /// This spawns the agent process, sends the initialize and session/new
    /// requests, and starts processing agent output in the background.
    ///
    /// For shared process mode, this skips subprocess spawning and initialization,
    /// and instead starts consuming from the shared process's stdout receiver.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The agent subprocess fails to spawn (standalone mode)
    /// - The ACP initialization handshake fails (standalone mode)
    /// - The session/new request fails
    pub async fn start(&mut self) -> Result<()> {
        self.start_with_handshake_timeout(ACP_HANDSHAKE_TIMEOUT).await
    }

    async fn start_with_handshake_timeout(&mut self, handshake_timeout: Duration) -> Result<()> {
        // Update state to Initializing
        self.entry.set_state(SessionState::Initializing).await;
        self.emit_event(SessionEvent::Status {
            status: ah_domain_types::TaskState::Running,
            ts: Utc::now(),
        })
        .await;

        // Check if using shared process mode
        if let Some(ref shared_process) = self.shared_process {
            // Shared process mode: skip subprocess spawning and initialize
            debug!(
                session_id = %self.entry.session_id(),
                "Starting ACP agent session in shared process mode"
            );

            // Send session/new request via shared process
            let session_new_request = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": {
                    "cwd": self.config.workspace_dir.as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| std::env::current_dir()
                            .unwrap_or_else(|_| PathBuf::from("/"))
                            .display()
                            .to_string()),
                    "mcpServers": [],
                    "_meta": {
                        "sessionId": self.entry.session_id()
                    }
                }
            });

            shared_process
                .send_message(&session_new_request.to_string())
                .await
                .context("Failed to send session/new request to shared process")?;

            debug!(
                session_id = %self.entry.session_id(),
                "Sent session/new request to shared process"
            );

            // Update state to Active
            self.entry.set_state(SessionState::Active).await;

            // Spawn background task to process routed messages from shared process
            self.spawn_shared_output_processor().await;

            self.configure_initial_model().await?;

            // Send initial prompt if provided
            let initial_prompt = self.config.initial_prompt.clone();
            if let Some(prompt) = initial_prompt {
                self.send_prompt(&prompt).await?;
            }

            info!(session_id = %self.entry.session_id(), "ACP agent session started in shared mode");

            return Ok(());
        }

        // Standalone mode: spawn agent subprocess using shared initialization logic
        debug!(
            session_id = %self.entry.session_id(),
            command = ?self.config.agent_command,
            "Spawning ACP agent subprocess"
        );

        // SSH-Remote-Sessions per-command allowlist (M12/M20): for a self-exec
        // agent that also forks many internal helpers (claude-agent-acp) under a
        // remote session, we cannot route ALL of its execs to the remote (its
        // helpers must stay local or ACP init breaks). Instead we stand up a
        // server-owned per-command allowlist and export its socket to the agent as
        // `AH_CMDTRACE_ALLOWLIST_SOCKET`: the shim rewrite-routes ONLY the tool
        // commands we insert here (learned from the agent's `session/update`
        // `tool_call`), leaving helpers local. The client-side writer lives in
        // `process_agent_line_static`. Gated on a real remote session so local
        // behavior is byte-for-byte unchanged.
        let mut agent_env_vars = self.config.agent_env_vars.clone();
        let remote_session = std::env::var_os("AH_REMOTE_COMMAND_EXEC_SOCKET").is_some()
            || matches!(
                self.command_redirect.lock().ok().as_deref(),
                Some(CommandRedirect::Remote { .. })
            );
        debug!(
            session_id = %self.entry.session_id(),
            remote_session,
            uses_command_allowlist =
                crate::agent_init::agent_uses_command_allowlist(&self.config.agent_command.binary),
            "Evaluated ACP agent command allowlist setup"
        );
        let mut claude_remote_bash_hook = None;
        if remote_session
            && crate::agent_init::agent_uses_command_allowlist(&self.config.agent_command.binary)
        {
            let real_shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
            agent_env_vars.retain(|(k, _)| k != "AH_CMDTRACE_REAL_SHELL");
            agent_env_vars.push(("AH_CMDTRACE_REAL_SHELL".to_string(), real_shell));
            // The Claude Code `PreToolUse` Bash hook is Claude-SPECIFIC: it does
            // the primary rewrite of Claude's Bash tool (run through a persistent
            // shell). Other allowlist-class agents (qwen-code) self-exec
            // `bash -c <cmd>` directly, which the command-trace shim's exec hooks
            // catch via the allowlist alone, so we do NOT write an irrelevant
            // Claude hook for them (qwen would ignore the `_meta.claudeCode`
            // field regardless). @spec specs/SSH-Remote-Sessions.md §4.5
            if crate::agent_init::agent_uses_claude_bash_hook(&self.config.agent_command.binary) {
                match write_claude_remote_bash_hook(&std::env::temp_dir(), self.entry.session_id())
                {
                    Ok(hook_path) => {
                        debug!(
                            session_id = %self.entry.session_id(),
                            hook_path = %hook_path.display(),
                            "Enabled ACP agent Claude remote Bash hook"
                        );
                        claude_remote_bash_hook = Some(hook_path);
                    }
                    Err(err) => {
                        warn!(
                            session_id = %self.entry.session_id(),
                            error = %err,
                            "Failed to create ACP agent Claude remote Bash hook"
                        );
                    }
                }
            }
            // M20: stand up the server-owned allowlist SERVICE — the SOLE
            // allowlist transport (consume-on-match). Bind a small unix-socket
            // CommandTraceServer holding a shared Allowlist, export its path to
            // the agent as `AH_CMDTRACE_ALLOWLIST_SOCKET`, and keep the shared
            // handle so the ACP client can insert declared tool commands
            // in-process while the agent's shim consumes via RPC.
            match self.start_allowlist_service().await {
                Ok((socket_path, service)) => {
                    agent_env_vars.retain(|(k, _)| k != "AH_CMDTRACE_ALLOWLIST_SOCKET");
                    agent_env_vars.push((
                        "AH_CMDTRACE_ALLOWLIST_SOCKET".to_string(),
                        socket_path.display().to_string(),
                    ));
                    debug!(
                        session_id = %self.entry.session_id(),
                        allowlist_socket = %socket_path.display(),
                        "Enabled ACP agent command allowlist service (consume-on-match)"
                    );
                    self.allowlist_service = Arc::new(Some(service));
                }
                Err(err) => {
                    // No file fallback: routing then fails safe to Local (the
                    // shim runs every exec locally when no allowlist socket is
                    // configured), which is preferable to losing hermeticity.
                    warn!(
                        session_id = %self.entry.session_id(),
                        error = %err,
                        "Failed to start allowlist service; commands run local (no routing)"
                    );
                }
            }
        }

        let mut init_config = AgentInitConfig::new()
            .protocol_version(self.config.protocol_version as u32)
            .client_capabilities(serde_json::json!({
                // Client capabilities only. `loadSession`, `promptCapabilities`
                // and `mcpCapabilities` are AGENT capabilities, read from the
                // response below into `agent_capabilities`.
                // Advertise terminal + fs capabilities so the agent DELEGATES
                // command exec and file writes to us via `terminal/create` /
                // `fs/{read,write}_text_file` (served below) instead of
                // self-exec'ing. Schema keys: ClientCapabilities in
                // vendor/agent-client-protocol-schema/rust/client.rs:502-530.
                "fs": {"readTextFile": true, "writeTextFile": true},
                "terminal": true
            }))
            .request_id(1)
            .env_vars(agent_env_vars);

        // Pass workspace directory to the agent subprocess.
        // This is essential for `in_place` working copy mode where the REST client
        // specifies the workspace directory and file operations use relative paths.
        if let Some(ref workspace_dir) = self.config.workspace_dir {
            init_config = init_config.working_dir(workspace_dir.clone());
        }

        let mut init_result = match tokio::time::timeout(
            handshake_timeout,
            spawn_and_initialize(&self.config.agent_command, &init_config),
        )
        .await
        {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                self.mark_start_failed().await;
                return Err(error).context("Failed to spawn and initialize ACP agent subprocess");
            }
            Err(_) => {
                self.mark_start_failed().await;
                return Err(anyhow::anyhow!(
                    "ACP initialize timed out after {} seconds",
                    handshake_timeout.as_secs_f64()
                ));
            }
        };

        self.agent_capabilities = Some(init_result.agent_capabilities.clone());
        debug!(
            session_id = %self.entry.session_id(),
            load_session = init_result.agent_capabilities.load_session,
            advertises_session_fork = init_result.agent_capabilities.session.fork,
            "Read agent capabilities from initialize response"
        );

        debug!(
            session_id = %self.entry.session_id(),
            response_preview = %serde_json::to_string(&init_result.init_response)
                .unwrap_or_else(|_| "invalid".to_string())
                .chars().take(100).collect::<String>(),
            "Received initialize response"
        );

        let auth_methods = init_result
            .init_response
            .pointer("/result/authMethods")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let advertised_auth_method_ids = auth_methods
            .iter()
            .filter_map(|method| method.get("id").and_then(Value::as_str))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let auth_method_id = select_headless_auth_method(auth_methods, |key| {
            agent_environment_has_credential(&init_config.env_vars, key)
        });
        let mut pending_messages: Vec<String> = Vec::new();

        if let Some(method_id) = auth_method_id {
            debug!(
                session_id = %self.entry.session_id(),
                method_id,
                "Sending headless authenticate request to agent"
            );

            let auth_request = serde_json::json!({
                "jsonrpc": "2.0",
                "id": "auth",
                "method": "authenticate",
                "params": {"methodId": method_id}
            });
            let auth_exchange = async {
                init_result
                    .stdin_writer
                    .send(auth_request.to_string())
                    .await
                    .context("Failed to send authenticate request")?;

                loop {
                    let message = init_result
                        .stdout_reader
                        .next()
                        .await
                        .ok_or_else(|| {
                            anyhow::anyhow!("Agent closed before sending authenticate response")
                        })?
                        .context("Failed to read authenticate response from agent")?;
                    let value = serde_json::from_str::<Value>(&message)
                        .context("Agent sent invalid JSON during authenticate")?;
                    let is_response = value.get("result").is_some() || value.get("error").is_some();
                    if is_response && value.get("id") == Some(&serde_json::json!("auth")) {
                        break Ok::<_, anyhow::Error>((message, value));
                    }
                    pending_messages.push(message);
                }
            };

            let (auth_response_line, auth_response) =
                match tokio::time::timeout(handshake_timeout, auth_exchange).await {
                    Ok(Ok(response)) => response,
                    Ok(Err(error)) => {
                        self.mark_start_failed().await;
                        return Err(error);
                    }
                    Err(_) => {
                        self.mark_start_failed().await;
                        return Err(anyhow::anyhow!(
                            "ACP authenticate method {method_id:?} timed out after {} seconds",
                            handshake_timeout.as_secs_f64()
                        ));
                    }
                };

            debug!(
                session_id = %self.entry.session_id(),
                response = %auth_response_line,
                "Received authenticate response"
            );
            if let Some(error) = jsonrpc_error_summary(&auth_response) {
                self.mark_start_failed().await;
                return Err(anyhow::anyhow!(
                    "ACP authenticate method {method_id:?} failed: {error}"
                ));
            }
        } else if !advertised_auth_method_ids.is_empty() {
            debug!(
                session_id = %self.entry.session_id(),
                methods = ?advertised_auth_method_ids,
                "No advertised headless ACP authentication method has an available credential; trying pre-provisioned agent state"
            );
        }

        // A resume of a generic ACP agent opens the agent's own earlier
        // session with `session/load` instead of starting one
        // (`specs/REST-Service/API.md` § Send Prompt to Existing Session, the
        // proposed amendment of 2026-12-02). The agent must advertise it.
        let load_session_id =
            std::env::var(ACP_LOAD_SESSION_ENV).ok().filter(|id| !id.trim().is_empty());
        let agent_loads_sessions = init_result.agent_capabilities.load_session;
        if let Some(id) = &load_session_id {
            if !agent_loads_sessions {
                return Err(anyhow::anyhow!(
                    "the agent does not advertise loadSession, so its session {id} cannot be resumed"
                ));
            }
        }

        // Send session/new request
        let mut session_new_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": self.config.workspace_dir.as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("/"))
                        .display()
                        .to_string()),
                "mcpServers": [],
                "_meta": {
                    "sessionId": self.entry.session_id()
                }
            }
        });
        if let Some(id) = &load_session_id {
            session_new_request["method"] = serde_json::json!("session/load");
            session_new_request["params"]["sessionId"] = serde_json::json!(id);
        }
        if let Some(hook_path) = claude_remote_bash_hook.as_ref() {
            session_new_request["params"]["_meta"]["claudeCode"]["options"]["settings"]["hooks"]
                ["PreToolUse"] = serde_json::json!([{
                "matcher": "Bash",
                "hooks": [{
                    "type": "command",
                    "command": hook_path.display().to_string()
                }]
            }]);
        }

        // Read messages until we get the session/new response (ID 2).
        // The agent may send requests (like terminal/create) while we're waiting.
        // We need to handle these requests to avoid deadlock.
        let session_new_exchange =
            async {
                init_result
                    .stdin_writer
                    .send(session_new_request.to_string())
                    .await
                    .context("Failed to send session/new request")?;

                loop {
                    let msg = init_result
                        .stdout_reader
                        .next()
                        .await
                        .ok_or_else(|| {
                            anyhow::anyhow!("Agent closed before sending session/new response")
                        })?
                        .context("Failed to read from agent stdout")?;

                    // Parse the message to check if it's our response
                    if let Ok(val) = serde_json::from_str::<Value>(&msg) {
                        // Check if this is a response (has "result" or "error" field) with ID 2
                        let is_response = val.get("result").is_some() || val.get("error").is_some();
                        if is_response && val.get("id") == Some(&serde_json::json!(2)) {
                            break Ok::<_, anyhow::Error>(msg);
                        }

                        // Check if this is a terminal/create request - we need to respond
                        if val.get("method") == Some(&serde_json::json!("terminal/create")) {
                            if let Some(request_id) = val.get("id") {
                                // Create a simple response to unblock the agent
                                // Use the request ID from the request and generate a terminal ID
                                let terminal_id = format!("init-term-{}", uuid::Uuid::new_v4());
                                let response = serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": request_id,
                                    "result": {
                                        "terminalId": terminal_id
                                    }
                                });
                                init_result.stdin_writer.send(response.to_string()).await.context(
                                    "Failed to send terminal/create response during init",
                                )?;
                            }
                            // Also queue this message for later processing by the output processor
                            pending_messages.push(msg);
                            continue;
                        }

                        // Queue other messages for the output processor
                        pending_messages.push(msg);
                    } else {
                        // Non-JSON message - queue it
                        pending_messages.push(msg);
                    }
                }
            };
        let session_new_response =
            match tokio::time::timeout(handshake_timeout, session_new_exchange).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    self.mark_start_failed().await;
                    return Err(error);
                }
                Err(_) => {
                    self.mark_start_failed().await;
                    return Err(anyhow::anyhow!(
                        "ACP session/new timed out after {} seconds",
                        handshake_timeout.as_secs_f64()
                    ));
                }
            };

        debug!(
            session_id = %self.entry.session_id(),
            response = %session_new_response,
            pending_count = pending_messages.len(),
            "Received session/new response"
        );

        // Parse session/new response to extract agent's session ID.
        if let Ok(response_val) = serde_json::from_str::<Value>(&session_new_response) {
            if let Some(error) = jsonrpc_error_summary(&response_val) {
                self.mark_start_failed().await;
                if is_auth_required_error(&response_val) && auth_method_id.is_none() {
                    return Err(anyhow::anyhow!(
                        "ACP session/new failed: {error}; agent advertised authentication methods \
                         {:?}, but none is a known headless method with an available credential. \
                         Pre-provision the agent's login state or configure a supported API-key \
                         credential",
                        advertised_auth_method_ids
                    ));
                }
                return Err(anyhow::anyhow!("ACP session/new failed: {error}"));
            }

            if let Some(result) = response_val.get("result") {
                self.selected_model = result
                    .get("configOptions")
                    .and_then(Value::as_array)
                    .and_then(|options| {
                        options
                            .iter()
                            .find(|option| option["category"] == "model" || option["id"] == "model")
                    })
                    .and_then(|option| option["currentValue"].as_str())
                    .or_else(|| result.pointer("/models/currentModelId").and_then(Value::as_str))
                    .map(str::to_owned);
                self.model_config_id = result
                    .get("configOptions")
                    .and_then(Value::as_array)
                    .and_then(|options| {
                        options
                            .iter()
                            .find(|option| option["category"] == "model" || option["id"] == "model")
                    })
                    .and_then(|option| option["id"].as_str())
                    .map(str::to_owned);
                let loaded_sid = load_session_id.as_deref();
                if let Some(agent_sid) =
                    loaded_sid.or_else(|| result.get("sessionId").and_then(|s| s.as_str()))
                {
                    if agent_sid != self.entry.session_id() {
                        // Agent is using a different session ID
                        self.entry.set_agent_session_id(Some(agent_sid.to_string())).await;
                        debug!(
                            session_id = %self.entry.session_id(),
                            agent_session_id = %agent_sid,
                            "Agent returned different session ID, will rewrite"
                        );

                        // Update message rewriter with agent session ID
                        let rewriter_arc = self.entry.rewriter();
                        let mut rewriter = rewriter_arc.lock().await;
                        *rewriter = MessageRewriter::new(
                            self.entry.session_id().to_string(),
                            Some(agent_sid.to_string()),
                        );
                    }
                }
            }
        }

        // Store process handle
        *self.agent_process.lock().await = Some(AgentProcessHandle::with_dedicated_process_group(
            init_result.child,
            init_result.stdin_writer,
            #[cfg(unix)]
            init_result.process_group,
        ));

        // Update state to Active
        self.entry.set_state(SessionState::Active).await;

        // Report the agent's own session id, so a later resume can open it
        // again with `session/load` (source `acp-load-session`) or knows it
        // cannot (`acp`).
        let native_session_id = self
            .entry
            .get_agent_session_id()
            .await
            .unwrap_or_else(|| self.entry.session_id().to_string());
        let report = SessionEvent::AgentSessionReport {
            report: ah_domain_types::AgentSessionReport {
                agent: "acp".to_string(),
                native_session_id,
                total_cost_usd: None,
                resumed: load_session_id.is_some(),
                reported_at_ms: u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default(),
                source: if agent_loads_sessions {
                    "acp-load-session"
                } else {
                    "acp"
                }
                .to_string(),
            },
            ts: Utc::now(),
        };
        Self::emit_event_static(
            report,
            &self.event_buffer,
            &self.sinks,
            &self.event_notify,
            self.entry.session_id(),
        )
        .await;

        // Spawn background task to process agent output
        self.spawn_output_processor(init_result.stdout_reader).await;

        // Process any messages that were queued during initialization.
        // These include session/update notifications that arrived before session/new response.
        if !pending_messages.is_empty() {
            let initialization_turn_end = Arc::new(AtomicBool::new(false));
            for msg in pending_messages {
                Self::process_agent_line_static(
                    self.entry.session_id(),
                    &msg,
                    &self.entry.state_handle(),
                    &self.entry.rewriter(),
                    &self.entry.executor(),
                    &self.config.workspace_dir,
                    &self.event_buffer,
                    &self.sinks,
                    &self.event_notify,
                    &self.pending_prompt_request_ids,
                    &self.pending_model_requests,
                    &self.turn_failure,
                    &self.entry,
                    &self.agent_process,
                    &Arc::new(AtomicBool::new(false)),
                    &initialization_turn_end,
                    &self.allowlist_service,
                )
                .await;
            }
        }

        self.configure_initial_model().await?;

        // Send initial prompt if provided
        let initial_prompt = self.config.initial_prompt.clone();
        if let Some(prompt) = initial_prompt {
            self.send_prompt(&prompt).await?;
        }

        info!(session_id = %self.entry.session_id(), "ACP agent session started");

        Ok(())
    }

    async fn mark_start_failed(&self) {
        self.entry.set_state(SessionState::Failed).await;
        *self.ended.lock().await = true;
        self.event_notify.notify_waiters();
    }

    /// Send a message to the agent (handles both standalone and shared process modes).
    ///
    /// This is an internal helper method that routes messages to either the
    /// standalone subprocess stdin or the shared process, depending on mode.
    ///
    /// # Arguments
    ///
    /// * `message` - The JSON-RPC message to send
    ///
    /// # Errors
    ///
    /// Returns an error if the agent is not running or if sending fails.
    async fn send_to_agent(&mut self, message: &str) -> Result<()> {
        if let Some(ref shared_process) = self.shared_process {
            // Shared process mode: send via SharedAgentProcess
            shared_process
                .send_message(message)
                .await
                .context("Failed to send message to shared process")?;

            // Update activity on shared process
            shared_process.update_activity().await;
        } else {
            // Standalone mode: send via subprocess stdin
            let mut process_guard = self.agent_process.lock().await;
            let process = process_guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Agent subprocess not running"))?;

            process
                .stdin_writer
                .send(message.to_string())
                .await
                .context("Failed to send message to agent")?;
        }

        Ok(())
    }

    /// Send a prompt to the agent.
    ///
    /// # Arguments
    ///
    /// * `prompt` - The prompt text to send
    ///
    /// # Errors
    ///
    /// Returns an error if the agent subprocess is not running or if sending fails.
    pub async fn set_model(&mut self, model_id: &str) -> Result<()> {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return Ok(());
        }

        // Use agent's session ID when available (agent may use different ID than client).
        // Fall back to client's session ID if agent didn't provide a different one.
        let session_id = self
            .entry
            .get_agent_session_id()
            .await
            .unwrap_or_else(|| self.entry.session_id().to_string());

        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request_id_key = format!("{}:model:{request_id}", self.entry.session_id());
        let (method, params) = match &self.model_config_id {
            Some(config_id) => (
                "session/set_config_option",
                serde_json::json!({
                    "sessionId": session_id, "configId": config_id, "value": model_id,
                }),
            ),
            None => (
                "session/set_model",
                serde_json::json!({
                    "sessionId": session_id, "modelId": model_id,
                }),
            ),
        };
        let set_model_request = serde_json::json!({
            "jsonrpc": "2.0", "id": request_id_key, "method": method, "params": params,
        });

        let key = request_id_key;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.pending_model_requests.lock().await.insert(key.clone(), sender);
        if let Some(shared) = &self.shared_process {
            shared
                .register_request_session(key.clone(), self.entry.session_id().to_string())
                .await;
        }
        let result = async {
            self.send_to_agent(&set_model_request.to_string()).await?;
            tokio::time::timeout(Duration::from_secs(15), receiver)
                .await
                .with_context(|| format!("ACP {method} timed out"))?
                .with_context(|| format!("ACP {method} response channel closed"))?
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("ACP {method} rejected {model_id}"))
        }
        .await;
        self.pending_model_requests.lock().await.remove(&key);
        if let Some(shared) = &self.shared_process {
            let _ = shared.take_request_session(&key).await;
        }
        if result.is_ok() {
            self.selected_model = Some(model_id.to_owned());
            self.emit_selected_model().await;
        }
        result
    }

    /// Model reported by the bridge or acknowledged by a selection request.
    pub fn selected_model(&self) -> Option<&str> {
        self.selected_model.as_deref()
    }

    /// Hold the agent's `session/request_permission` requests for a person's
    /// answer from now on, instead of approving them
    /// ([`crate::session_entry::HeldPermissions`]).
    pub fn set_hold_permission_requests(&self, holding: bool) {
        self.entry.held_permissions().set_holding(holding);
    }

    /// Answer the oldest held permission request with `answer`: the label
    /// (or id) of one of the options the agent offered. `Ok(false)` when no
    /// request is held, or `answer` names none of its options (the request
    /// stays held).
    ///
    /// # Errors
    ///
    /// Returns an error if the answer cannot be written to the agent.
    pub async fn answer_held_permission(&mut self, answer: &str) -> Result<bool> {
        let Some(held) = self.entry.held_permissions().take_oldest() else {
            return Ok(false);
        };
        let answer = answer.trim();
        let chosen = held.options.iter().find_map(|option| {
            let id = option.get("optionId").and_then(Value::as_str)?;
            let name = option.get("name").and_then(Value::as_str).unwrap_or(id);
            (name == answer || id == answer).then(|| id.to_string())
        });
        let Some(option_id) = chosen else {
            self.entry.held_permissions().hold(held);
            return Ok(false);
        };
        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": held.request_id,
            "result": { "outcome": { "outcome": "selected", "optionId": option_id } }
        });
        self.send_to_agent(&response.to_string()).await?;
        Ok(true)
    }

    /// Interrupt the agent's current turn and keep the session: the ACP
    /// `session/cancel` notification for the agent's session
    /// (`specs/REST-Service/API.md` § Interrupt the Current Turn). The agent
    /// answers the pending `session/prompt` with `stopReason: cancelled`;
    /// unlike [`Self::stop`], the agent process and the session stay.
    ///
    /// # Errors
    ///
    /// Returns an error if the notification cannot be written to the agent.
    pub async fn cancel_turn(&mut self) -> Result<()> {
        let session_id = self
            .entry
            .get_agent_session_id()
            .await
            .unwrap_or_else(|| self.entry.session_id().to_string());
        let cancel = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": session_id }
        });
        self.send_to_agent(&cancel.to_string()).await
    }

    pub async fn send_prompt(&mut self, prompt: &str) -> Result<()> {
        // Use agent's session ID when available (agent may use different ID than client).
        // Fall back to client's session ID if agent didn't provide a different one.
        let session_id = self
            .entry
            .get_agent_session_id()
            .await
            .unwrap_or_else(|| self.entry.session_id().to_string());

        // ACP protocol requires prompt to be Vec<ContentBlock>, not plain strings.
        // ContentBlock::Text format: {"type": "text", "text": "..."}
        // session/prompt is a REQUEST (expects response), not a notification.
        // Use unique request IDs (initialize=1, session/new=2, then monotonic).
        let request_seq = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request_id = if self.shared_process.is_some() {
            Value::String(format!("{}:prompt:{request_seq}", self.entry.session_id()))
        } else {
            Value::Number(serde_json::Number::from(request_seq))
        };
        let request_id_key = jsonrpc_id_key(&request_id).expect("JSON-RPC id key");
        let prompt_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{
                    "type": "text",
                    "text": prompt
                }]
            }
        });

        {
            let mut pending = self.pending_prompt_request_ids.lock().await;
            pending.insert(request_id_key.clone());
            info!(
                session_id = %self.entry.session_id(),
                request_id = %request_id_key,
                pending_count = pending.len(),
                "Registered pending prompt request id — awaiting PromptResponse"
            );
        }

        if let Some(shared_process) = &self.shared_process {
            shared_process
                .register_request_session(
                    request_id_key.clone(),
                    self.entry.session_id().to_string(),
                )
                .await;
        }

        if let Err(err) = self.send_to_agent(&prompt_request.to_string()).await {
            let mut pending = self.pending_prompt_request_ids.lock().await;
            pending.remove(&request_id_key);
            if let Some(shared_process) = &self.shared_process {
                let _ = shared_process.take_request_session(&request_id_key).await;
            }
            return Err(err);
        }

        debug!(
            session_id = %self.entry.session_id(),
            prompt_len = prompt.len(),
            request_id = %request_id_key,
            "Sent prompt to agent"
        );

        Ok(())
    }

    /// Send a response to a permission request.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The ID of the permission request
    /// * `allowed` - Whether to allow the requested permission
    ///
    /// # Errors
    ///
    /// Returns an error if the agent subprocess is not running or if sending fails.
    pub async fn respond_to_permission(&mut self, request_id: &str, allowed: bool) -> Result<()> {
        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "outcome": if allowed { "allow" } else { "deny" }
            }
        });

        self.send_to_agent(&response.to_string()).await?;

        debug!(
            session_id = %self.entry.session_id(),
            request_id = %request_id,
            allowed = allowed,
            "Sent permission response to agent"
        );

        Ok(())
    }

    /// Gracefully stop the session.
    ///
    /// This sends a cancel notification to the agent and waits for it to exit.
    /// For shared process mode, this removes the session from the shared process
    /// but does not kill the underlying agent process.
    ///
    /// # Errors
    ///
    /// Returns an error if the agent fails to stop gracefully.
    pub async fn stop(&mut self) -> Result<()> {
        debug!(session_id = %self.entry.session_id(), "Stopping ACP agent session");

        // Send cancel notification
        let cancel_notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {
                "sessionId": self.entry.session_id()
            }
        });

        // Send cancel notification through appropriate channel
        let _ = self.send_to_agent(&cancel_notification.to_string()).await;

        // Handle cleanup based on mode
        if let Some(ref shared_process) = self.shared_process {
            // Shared process mode: remove session from shared process
            let is_last = shared_process.remove_session(self.entry.session_id()).await;
            debug!(
                session_id = %self.entry.session_id(),
                is_last_session = is_last,
                "Removed session from shared process"
            );
            // Note: The shared process itself is not killed, only this session is detached
        } else {
            // Standalone mode: retain the handle while waiting. Taking it only
            // inside the timeout future used to drop the handle on timeout,
            // leaving no process available for the subsequent kill attempt.
            let timeout_duration = tokio::time::Duration::from_secs(5);
            if let Some(mut process) = self.agent_process.lock().await.take() {
                match tokio::time::timeout(timeout_duration, process.child.wait()).await {
                    Ok(Ok(_)) => {
                        // A launcher may exit while a reparented payload remains
                        // in the group and keeps ACP stdout open.
                        if let Err(error) = process.start_kill_tree() {
                            warn!(
                                session_id = %self.entry.session_id(),
                                %error,
                                "Failed to clean up remaining ACP process-group members"
                            );
                        }
                    }
                    Ok(Err(error)) => {
                        warn!(
                            session_id = %self.entry.session_id(),
                            %error,
                            "Failed while waiting for ACP agent to exit"
                        );
                        let _ = process.kill_tree().await;
                    }
                    Err(_) => {
                        warn!(
                            session_id = %self.entry.session_id(),
                            "Agent did not exit gracefully, killing its process group"
                        );
                        let _ = process.kill_tree().await;
                    }
                }
            }
        }

        *self.ended.lock().await = true;
        let failed = self.turn_failure.lock().await.is_some();
        self.entry
            .set_state(if failed {
                SessionState::Failed
            } else {
                SessionState::Completed
            })
            .await;
        self.event_notify.notify_waiters();

        info!(session_id = %self.entry.session_id(), "ACP agent session stopped");

        Ok(())
    }

    /// Run until the session ends (for push mode with sinks).
    ///
    /// This is a convenience method that waits until the session ends.
    /// Use this when you have attached sinks and want to keep the session alive.
    ///
    /// # Errors
    ///
    /// Returns an error if the session fails during execution.
    pub async fn run_until_ended(&mut self) -> Result<()> {
        loop {
            // Register the waiter before inspecting `ended`. `notify_waiters()`
            // does not retain a permit for a waiter created later, so checking
            // the flag first leaves a lost-wakeup window when a fast agent
            // finishes between the check and `notified().await`.
            let notified = self.event_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if let Some(reason) = self.turn_failure.lock().await.clone() {
                anyhow::bail!("ACP turn failed: {reason}");
            }
            if *self.ended.lock().await {
                break;
            }
            notified.await;
        }
        Ok(())
    }

    /// Subscribe to raw JSON message broadcast (for access point clients).
    ///
    /// Returns None if broadcast mode is not enabled (backlog_size and event_cache_size both 0).
    /// When broadcast mode is enabled, subscribers receive raw ACP JSON messages in real-time.
    ///
    /// # Returns
    ///
    /// * `Some(Receiver<String>)` - A receiver for raw JSON messages if broadcast is enabled
    /// * `None` - If broadcast mode is not enabled
    pub fn subscribe_raw(&self) -> Option<broadcast::Receiver<String>> {
        self.entry.subscribe()
    }

    /// Get message backlog for late joiners.
    ///
    /// Returns a copy of all messages currently in the backlog. The backlog contains
    /// raw ACP JSON messages, bounded by the configured backlog_size.
    ///
    /// # Returns
    ///
    /// A vector of raw JSON message strings in chronological order.
    pub async fn get_backlog(&self) -> Vec<String> {
        self.entry.get_backlog().await
    }

    /// Get translated events cache for semantic queries.
    ///
    /// Returns a copy of all translated SessionEvents currently in the cache.
    /// The cache contains SessionEvents translated from ACP messages, bounded by
    /// the configured event_cache_size.
    ///
    /// # Returns
    ///
    /// A vector of SessionEvents in chronological order.
    pub async fn get_translated_events(&self) -> Vec<SessionEvent> {
        self.entry.get_events().await
    }

    /// Spawn a background task to process routed messages from shared process.
    ///
    /// This task reads lines from the shared process's message router via
    /// the stdout_receiver channel, parses ACP messages, intercepts terminal/create
    /// requests, and emits SessionEvents.
    async fn spawn_shared_output_processor(&self) {
        let session_id = self.entry.session_id().to_string();
        let state = self.entry.state_handle();
        let message_rewriter = self.entry.rewriter();
        let terminal_executor = self.entry.executor();
        let event_buffer = self.event_buffer.clone();
        let sinks = self.sinks.clone();
        let event_notify = self.event_notify.clone();
        let pending_prompt_request_ids = self.pending_prompt_request_ids.clone();
        let pending_model_requests = self.pending_model_requests.clone();
        let turn_failure = self.turn_failure.clone();
        let ended = self.ended.clone();
        let workspace_dir = self.config.workspace_dir.clone();
        let shared_stdout_receiver = self.shared_stdout_receiver.clone();
        let entry = self.entry.clone();
        let allowlist_service = self.allowlist_service.clone();
        // In shared mode, we don't have direct access to agent stdin.
        // Terminal/create responses are handled by the access point's message routing.
        let agent_process: Arc<Mutex<Option<AgentProcessHandle>>> = Arc::new(Mutex::new(None));

        tokio::spawn(async move {
            // Take ownership of the receiver
            let mut receiver = {
                let mut handle_guard = shared_stdout_receiver.lock().await;
                if let Some(handle) = handle_guard.take() {
                    handle.stdout_receiver
                } else {
                    error!(
                        session_id = %session_id,
                        "Shared stdout receiver already consumed"
                    );
                    return;
                }
            };

            // Process messages from the receiver
            let shared_turn_end = Arc::new(AtomicBool::new(false));
            while let Some(line) = receiver.recv().await {
                // Process the line using the same logic as standalone mode
                Self::process_agent_line_static(
                    &session_id,
                    &line,
                    &state,
                    &message_rewriter,
                    &terminal_executor,
                    &workspace_dir,
                    &event_buffer,
                    &sinks,
                    &event_notify,
                    &pending_prompt_request_ids,
                    &pending_model_requests,
                    &turn_failure,
                    &entry,
                    &agent_process,
                    &Arc::new(AtomicBool::new(false)),
                    &shared_turn_end,
                    &allowlist_service,
                )
                .await;
            }

            // Receiver closed - shared process has stopped routing to this session
            info!(session_id = %session_id, "Shared process message receiver closed");

            // Wait for any sandbox commands still running in the terminal executor
            // before emitting the terminal status (same rationale as spawn_output_processor).
            {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
                loop {
                    let count = terminal_executor.lock().await.running_count().await;
                    if count == 0 {
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        warn!(
                            session_id = %session_id,
                            running_commands = count,
                            "Timed out waiting for sandbox commands to finish before session end"
                        );
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }

            // Emit a terminal Status event so the TUI transitions the card.
            Self::emit_event_static(
                SessionEvent::Status {
                    status: ah_domain_types::TaskState::Completed,
                    ts: Utc::now(),
                },
                &event_buffer,
                &sinks,
                &event_notify,
                &session_id,
            )
            .await;

            // Update state and notify
            *state.lock().await = SessionState::Completed;
            *ended.lock().await = true;

            // Notify sinks
            let mut sinks_guard = sinks.lock().await;
            for sink in sinks_guard.iter_mut() {
                sink.on_session_ended(&session_id, None);
            }

            event_notify.notify_waiters();

            debug!(
                session_id = %session_id,
                "Shared output processor terminated"
            );
        });
    }

    /// Spawn a background task to process agent output.
    ///
    /// This task reads lines from the agent's stdout, parses ACP messages,
    /// intercepts terminal/create requests, and emits SessionEvents.
    async fn spawn_output_processor(
        &self,
        mut stdout_reader: FramedRead<tokio::process::ChildStdout, LinesCodec>,
    ) {
        let session_id = self.entry.session_id().to_string();
        let state = self.entry.state_handle();
        let message_rewriter = self.entry.rewriter();
        let terminal_executor = self.entry.executor();
        let event_buffer = self.event_buffer.clone();
        let sinks = self.sinks.clone();
        let event_notify = self.event_notify.clone();
        let pending_prompt_request_ids = self.pending_prompt_request_ids.clone();
        let pending_model_requests = self.pending_model_requests.clone();
        let turn_failure = self.turn_failure.clone();
        let ended = self.ended.clone();
        let agent_process = self.agent_process.clone();
        let workspace_dir = self.config.workspace_dir.clone();
        let entry = self.entry.clone();
        let allowlist_service = self.allowlist_service.clone();
        let terminate_after_turn = Arc::clone(&self.terminate_after_turn);
        let turn_end_terminated = Arc::new(AtomicBool::new(false));

        tokio::spawn(async move {
            while let Some(line_result) = stdout_reader.next().await {
                let line = match line_result {
                    Ok(line) => line,
                    Err(err) => {
                        error!(
                            session_id = %session_id,
                            error = %err,
                            "Error reading from agent stdout"
                        );
                        break;
                    }
                };

                // Process the line
                Self::process_agent_line_static(
                    &session_id,
                    &line,
                    &state,
                    &message_rewriter,
                    &terminal_executor,
                    &workspace_dir,
                    &event_buffer,
                    &sinks,
                    &event_notify,
                    &pending_prompt_request_ids,
                    &pending_model_requests,
                    &turn_failure,
                    &entry,
                    &agent_process,
                    &terminate_after_turn,
                    &turn_end_terminated,
                    &allowlist_service,
                )
                .await;
            }

            // Agent stdout closed - process has exited
            info!(session_id = %session_id, "Agent process stdout closed");

            // Wait for process to fully exit
            let exit_code = {
                let mut process_guard = agent_process.lock().await;
                if let Some(mut process) = process_guard.take() {
                    match process.child.wait().await {
                        Ok(status) => status.code(),
                        Err(err) => {
                            error!(
                                session_id = %session_id,
                                error = %err,
                                "Error waiting for agent process"
                            );
                            None
                        }
                    }
                } else {
                    None
                }
            };

            // Wait for any sandbox commands still running in the terminal executor
            // before emitting the terminal status.  The agent may have exited while
            // a sandbox command launched via terminal/create is still executing.
            // The spawned monitoring task emits ToolResult events when the command
            // finishes, so we must let it complete before signalling session end.
            {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
                loop {
                    let count = terminal_executor.lock().await.running_count().await;
                    if count == 0 {
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        warn!(
                            session_id = %session_id,
                            running_commands = count,
                            "Timed out waiting for sandbox commands to finish before session end"
                        );
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }

            // Emit a terminal Status event so the TUI transitions the card.
            // This is a safety net for agents that don't send an explicit
            // completion signal (PromptResponse / stopReason) before exiting.
            let turn_end_was_terminal = turn_end_terminated.load(Ordering::Acquire);
            let succeeded = turn_failure.lock().await.is_none()
                && (exit_code == Some(0) || turn_end_was_terminal);
            let final_task_state = if succeeded {
                ah_domain_types::TaskState::Completed
            } else {
                ah_domain_types::TaskState::Failed
            };
            Self::emit_event_static(
                SessionEvent::Status {
                    status: final_task_state,
                    ts: Utc::now(),
                },
                &event_buffer,
                &sinks,
                &event_notify,
                &session_id,
            )
            .await;

            // Update state and notify (must agree with final_task_state above)
            let final_state = if succeeded {
                SessionState::Completed
            } else {
                SessionState::Failed
            };
            *state.lock().await = final_state;
            *ended.lock().await = true;

            // Notify sinks
            let mut sinks_guard = sinks.lock().await;
            for sink in sinks_guard.iter_mut() {
                sink.on_session_ended(&session_id, exit_code);
            }

            event_notify.notify_waiters();

            debug!(
                session_id = %session_id,
                exit_code = ?exit_code,
                "Agent output processor terminated"
            );
        });
    }

    /// Stand up the session's server-owned allowlist service (M20 step 2).
    ///
    /// Binds a small unix-socket [`CommandTraceServer`](ah_command_trace_server::CommandTraceServer)
    /// holding a fresh shared [`Allowlist`](ah_cmdtrace_allowlist::Allowlist).
    /// The server answers the agent shim's atomic `AllowlistMatchConsume` RPCs
    /// (consume-on-match) and `AllowlistInsert` writes; this process also holds
    /// the same shared handle to insert declared tool commands in-process. The
    /// socket lives in a short-lived temp dir (kept in the returned service to
    /// dodge the unix-socket path-length limit). Returns the socket path (to
    /// export as `AH_CMDTRACE_ALLOWLIST_SOCKET`) and the service handle (to keep
    /// the server task alive for the session).
    async fn start_allowlist_service(&self) -> Result<(PathBuf, AllowlistService)> {
        use ah_command_trace_server::CommandTraceServer;

        let dir = tempfile::Builder::new()
            .prefix("ah-cmdtrace-allowlist-")
            .tempdir()
            .context("create allowlist socket temp dir")?;
        let socket_path = dir.path().join("allowlist.sock");

        let allowlist: ah_command_trace_server::SharedAllowlist = Arc::new(std::sync::Mutex::new(
            ah_cmdtrace_allowlist::Allowlist::new(),
        ));

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();

        let mut server =
            CommandTraceServer::new(&socket_path).with_allowlist(Arc::clone(&allowlist));
        // The allowlist ops are answered by the server's authority; non-allowlist
        // requests are not expected on this socket, so the handler is a no-op.
        let handler = move |_req: ah_command_trace_proto::Request| async move {
            None::<ah_command_trace_proto::Response>
        };
        tokio::spawn(async move {
            if let Err(err) = server.run(handler, shutdown_rx).await {
                warn!(error = %err, "allowlist service socket server exited with error");
            }
        });

        // Wait until the socket is bound so the entry is routable before the
        // agent starts exec'ing. Bounded so a bind failure falls back to the
        // file transport instead of hanging session startup.
        let mut bound = false;
        for _ in 0..100 {
            if socket_path.exists() {
                bound = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        if !bound {
            anyhow::bail!(
                "allowlist service socket {} did not bind within timeout",
                socket_path.display()
            );
        }

        Ok((
            socket_path,
            AllowlistService {
                allowlist,
                _shutdown: shutdown_tx,
                _dir: dir,
            },
        ))
    }

    /// If `line` is a `session/update` `tool_call` / `tool_call_update` carrying
    /// a shell command, insert that command string into the server-owned
    /// per-command allowlist `authority` so the agent's command-trace shim will
    /// rewrite-route it to the remote command-exec service (see the
    /// `allowlist_service` field). Extracts the command from either
    /// `params.update.rawInput.command` (the structured tool input) or
    /// `params.update.title` (which the claude-agent-acp Bash tool sets verbatim to
    /// the command). Best-effort and idempotent: a command already present is not
    /// re-inserted, so repeated `tool_call_update`s for the same tool-use don't
    /// grow the set. Fails open (never blocks message processing).
    fn maybe_append_allowlisted_command(
        authority: Option<&ah_command_trace_server::SharedAllowlist>,
        line: &str,
    ) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        // Two frames carry the declared shell command, both BEFORE the agent
        // self-execs it:
        //   * `session/update` `tool_call` / `tool_call_update` → `params.update`
        //   * `session/request_permission` (the agent blocks on our response
        //     before running the tool) → `params.toolCall`
        // Handle both so the entry is present regardless of which arrives first.
        let carrier = if v.pointer("/method").and_then(|m| m.as_str())
            == Some("session/request_permission")
        {
            v.pointer("/params/toolCall")
        } else {
            v.pointer("/params/update").filter(|u| {
                matches!(
                    u.get("sessionUpdate").and_then(|s| s.as_str()),
                    Some("tool_call") | Some("tool_call_update")
                )
            })
        };
        let Some(update) = carrier else {
            return;
        };
        // Prefer the structured command; fall back to the human title (the
        // claude Bash tool sets `title` to the command string itself; cursor sets
        // it to the backtick-wrapped command).
        let cmd = update
            .pointer("/rawInput/command")
            .and_then(|c| c.as_str())
            .or_else(|| update.get("title").and_then(|t| t.as_str()));
        let Some(cmd) = cmd else {
            return;
        };
        let mut cmd = cmd.trim();
        // cursor-agent's `session/request_permission` `toolCall.title` wraps the
        // command in a single pair of backticks (e.g. "`printf … > file; …`").
        // Strip them so the allowlist entry matches the actual exec'd command
        // string (which has no backticks). Only strip a MATCHED surrounding pair.
        if cmd.len() >= 2 && cmd.starts_with('`') && cmd.ends_with('`') {
            cmd = cmd[1..cmd.len() - 1].trim();
        }
        if cmd.is_empty() {
            return;
        }
        // The streaming `tool_call` frame (before the command is known) carries a
        // placeholder `title: "Terminal"` with an empty `rawInput`. Don't
        // allowlist the placeholder — the real command arrives in the following
        // `tool_call_update` / permission frame.
        if cmd == "Terminal" {
            return;
        }
        // Insert into the server-owned allowlist authority IN-PROCESS (M20, sole
        // transport). This is the same shared `Allowlist` the socket server hands
        // to the agent shim's `AllowlistMatchConsume` RPCs, so the entry is
        // authoritative and consumed exactly once on the tool command's exec.
        // Insert is idempotent by signature (repeated `tool_call_update`s for the
        // same tool-use don't grow the set).
        if let Some(authority) = authority {
            if let Ok(mut list) = authority.lock() {
                if list.insert(ah_cmdtrace_allowlist::AllowlistEntry::new(cmd)) {
                    debug!(
                        command_len = cmd.len(),
                        "Inserted ACP agent command into allowlist service"
                    );
                }
            }
        }
    }

    /// From a `session/request_permission` request value, pick the `optionId` of
    /// an offered option that GRANTS the permission, preferring a one-shot allow
    /// (`kind == "allow_once"`) over a persistent allow (`kind == "allow_always"`).
    /// Returns `None` when the request carries no options or none is an allow
    /// variant (the caller then falls back to a best-effort default). Reading the
    /// id from the request's own `options` keeps auto-approval correct across
    /// agents that use different option ids (e.g. claude-agent-acp offers `allow`,
    /// not `allow_once`).
    fn select_permission_allow_option(val: &Value) -> Option<String> {
        let options = val.pointer("/params/options").and_then(|o| o.as_array())?;
        let id_for_kind = |want: &str| -> Option<String> {
            options
                .iter()
                .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some(want))
                .and_then(|o| o.get("optionId").and_then(|i| i.as_str()))
                .map(|s| s.to_string())
        };
        id_for_kind("allow_once").or_else(|| id_for_kind("allow_always"))
    }

    /// Build the auto-answer for a Grok `_x.ai/ask_user_question` request.
    ///
    /// Grok surfaces its genuine `ask_user_question` tool over an ACP extension
    /// request (method `_x.ai/ask_user_question`, an inbound JSON-RPC request
    /// carrying an `id`) EVEN under `--always-approve` (which only auto-approves
    /// tool-execution permission prompts, not questions). The request params are:
    ///
    /// ```json
    /// { "sessionId": "…", "toolCallId": "…", "mode": "default",
    ///   "questions": [ { "question": "…", "multiSelect": false,
    ///                    "options": [ { "label": "…", "description": "…" } ] } ] }
    /// ```
    ///
    /// The accepted response (reverse-engineered from Grok 0.2.82's deserializer)
    /// is a tagged outcome — the answering variant is `accepted` and it requires
    /// an `answers` MAP (object) whose values are the chosen option labels:
    ///
    /// ```json
    /// { "outcome": "accepted", "answers": { "<question>": "<option label>" } }
    /// ```
    ///
    /// (Other outcomes Grok accepts: `chat_about_this`, `skip_interview`,
    /// `cancelled`.) The map key is not validated by Grok — it maps answers back
    /// to questions by position/tool-call id — so we key by the question text for
    /// readability. We auto-select the FIRST option of each question, which is
    /// Grok's recommended-option convention (the recommended option is placed
    /// first, labelled "… (Recommended)").
    ///
    /// Returns `None` when the request carries no answerable questions/options.
    fn build_question_answer(val: &Value) -> Option<Value> {
        let questions = val.pointer("/params/questions").and_then(|q| q.as_array())?;
        let mut answers = serde_json::Map::new();
        for (idx, question) in questions.iter().enumerate() {
            let options = question.get("options").and_then(|o| o.as_array());
            let Some(label) = options
                .and_then(|opts| opts.first())
                .and_then(|opt| opt.get("label").and_then(|l| l.as_str()))
            else {
                continue;
            };
            // Key by the question text when present (readability only — Grok does
            // not validate the key); fall back to a positional key.
            let key = question
                .get("question")
                .and_then(|q| q.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("question_{idx}"));
            answers.insert(key, Value::String(label.to_string()));
        }
        if answers.is_empty() {
            return None;
        }
        Some(serde_json::json!({
            "outcome": "accepted",
            "answers": Value::Object(answers),
        }))
    }

    /// Detect a qwen-code `ask_user_question` surfaced over ACP as a
    /// `session/request_permission` request, and build the answered outcome.
    ///
    /// Unlike grok (which uses a custom `_x.ai/ask_user_question` request) or
    /// gemini (which self-resolves `ask_user` internally and never asks the
    /// client — verified first-hand against gemini-cli 0.40.1 `--acp`), qwen-code
    /// 0.14.5 surfaces its genuine `ask_user_question` tool over the STANDARD ACP
    /// `session/request_permission` request. The request is distinguishable from a
    /// tool-execution approval gate because its `params.toolCall.rawInput` carries
    /// a non-empty `questions` array (and `kind == "think"`); a normal approval
    /// gate carries `rawInput.command` (or an edit/mcp payload) and never
    /// `questions`. Verified first-hand: the offered `options` are only
    /// `{proceed_once:"Submit", cancel:"Cancel"}` — they do NOT encode the chosen
    /// answer.
    ///
    /// qwen's ACP bridge decodes our response as
    /// `onConfirm(parse(outcome.optionId), { answers: output.answers })`
    /// (verified in the qwen-code 0.14.5 bundle:
    /// `await confirmationDetails.onConfirm(outcome, { answers: output.answers })`).
    /// So the answered response MUST select `proceed_once` (the "Submit" outcome)
    /// AND carry a TOP-LEVEL `answers` object. `answers` is keyed by question
    /// INDEX (as a string) → the chosen option LABEL; qwen renders it as
    /// `**<header>**: <label>` (its `execute()` does
    /// `parseInt(key) → questions[idx].header`, `value = label`). Without a
    /// non-empty `answers`, qwen records "User has provided the following
    /// answers:\n\n" (EMPTY) and the choice never round-trips.
    ///
    /// We auto-select the FIRST option of each question (the scenario/capability
    /// convention places the recommended option first, matching the grok policy in
    /// [`Self::build_question_answer`] and the `session/request_permission`
    /// auto-approval policy). Returns `None` when the request is a plain approval
    /// gate (no `questions`), so the caller falls through to the normal
    /// allow-option path unchanged.
    fn build_qwen_question_permission_answer(val: &Value) -> Option<Value> {
        let questions =
            val.pointer("/params/toolCall/rawInput/questions").and_then(|q| q.as_array())?;
        if questions.is_empty() {
            return None;
        }
        let mut answers = serde_json::Map::new();
        for (idx, question) in questions.iter().enumerate() {
            let label = question
                .get("options")
                .and_then(|o| o.as_array())
                .and_then(|opts| opts.first())
                .and_then(|opt| opt.get("label").and_then(|l| l.as_str()));
            if let Some(label) = label {
                // qwen keys answers by question index (stringified); the value is
                // the chosen option label.
                answers.insert(idx.to_string(), Value::String(label.to_string()));
            }
        }
        if answers.is_empty() {
            return None;
        }
        // proceed_once == qwen's "Submit" outcome; `answers` carries the selection.
        Some(serde_json::json!({
            "outcome": {
                "outcome": "selected",
                "optionId": "proceed_once"
            },
            "answers": Value::Object(answers),
        }))
    }

    /// Build a response only when AH can satisfy the request without user
    /// input. Returning `None` is load-bearing: the caller must preserve the
    /// paused state when no supported question answer or allow option exists.
    fn build_auto_permission_response(val: &Value) -> Option<(Value, bool)> {
        if val.get("id").is_none()
            || val.get("method").and_then(Value::as_str) != Some("session/request_permission")
        {
            return None;
        }

        if let Some(answer) = Self::build_qwen_question_permission_answer(val) {
            return Some((answer, true));
        }

        let option_id = Self::select_permission_allow_option(val)?;
        Some((
            serde_json::json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": option_id
                }
            }),
            false,
        ))
    }

    /// Process a line from agent stdout (static version for spawn).
    ///
    /// This parses the line as a JSON-RPC message, checks for terminal/create
    /// interception, rewrites IDs, and emits SessionEvents.
    ///
    /// When broadcast mode is enabled, this also:
    /// - Stores raw JSON in backlog BEFORE transformation
    /// - Broadcasts raw JSON to subscribers
    /// - Stores translated events in cache
    #[allow(clippy::too_many_arguments)]
    async fn process_agent_line_static(
        session_id: &str,
        line: &str,
        state: &Arc<Mutex<SessionState>>,
        message_rewriter: &Arc<Mutex<MessageRewriter>>,
        terminal_executor: &Arc<Mutex<TerminalCommandExecutor>>,
        workspace_dir: &Option<PathBuf>,
        event_buffer: &Arc<Mutex<VecDeque<SessionEvent>>>,
        sinks: &SinkList,
        event_notify: &Arc<Notify>,
        pending_prompt_request_ids: &Arc<Mutex<HashSet<String>>>,
        pending_model_requests: &PendingModelRequests,
        turn_failure: &Arc<Mutex<Option<String>>>,
        entry: &UnifiedSessionEntry,
        agent_process: &Arc<Mutex<Option<AgentProcessHandle>>>,
        terminate_after_turn: &Arc<AtomicBool>,
        turn_end_terminated: &Arc<AtomicBool>,
        allowlist_service: &Arc<Option<AllowlistService>>,
    ) {
        // SSH-Remote-Sessions per-command allowlist (M12): when this session runs
        // a self-exec agent under allowlist mode, learn the declared tool command
        // from the agent's `session/update` `tool_call` and append it to the
        // allowlist file BEFORE the agent self-execs it. The agent's command-trace
        // shim then rewrite-routes only that command to the remote command-exec
        // service; its internal helper execs stay local. The `tool_call`
        // notification is emitted when the tool-use content block starts streaming
        // — well before the embedded CLI runs the command — so the entry is in
        // place in time. Populates the authoritative allowlist service (M20, sole
        // transport). No-op when it is not configured (local sessions /
        // always-route agents), keeping their behavior unchanged.
        let allowlist_authority = allowlist_service.as_ref().as_ref().map(|s| &s.allowlist);
        if allowlist_authority.is_some() {
            Self::maybe_append_allowlisted_command(allowlist_authority, line);
        }

        // Parse method for logging and later processing
        let method = serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|v| v.get("method").and_then(|m| m.as_str()).map(String::from));
        tracing::trace!(
            session_id = %session_id,
            method = ?method,
            line_len = line.len(),
            "process_agent_line_static: received ACP message"
        );

        let mut val: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                // Preserve diagnostics without parsing them a second time.
                entry.add_to_backlog(line.to_owned()).await;
                entry.broadcast(line);
                let event = SessionEvent::Log {
                    level: ah_domain_types::LogLevel::Info,
                    message: format!("[bridge stdout] {line}"),
                    tool_execution_id: None,
                    ts: Utc::now(),
                };
                entry.add_event(event.clone()).await;
                Self::emit_event_static(event, event_buffer, sinks, event_notify, session_id).await;
                return;
            }
        };
        let prompt_status =
            take_pending_prompt_response_status(&val, pending_prompt_request_ids).await;

        // Use the unified helper to add message to backlog and translate to SessionEvents
        // This replaces the inline backlog + translation code that was here
        let mut translated_events = if prompt_status.is_some() {
            // Correlated prompt responses have lifecycle policy below. Do not
            // cache the generic translator's terminal Failed before deciding
            // whether this is merely a retryable interactive turn failure.
            entry.add_to_backlog(line.to_owned()).await;
            Vec::new()
        } else {
            entry.add_message_with_translation(line).await
        };

        // A permission request is a transient same-turn gate, not a turn
        // boundary. The generic translation emits `Status: Paused`, which
        // non-interactive clients interpret as completed. Suppress that status
        // only when this session has a live process and can send the automatic
        // answer below; otherwise preserve Paused so a real waiting state remains
        // visible instead of being hidden.
        let auto_answerable_permission = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|request| Self::build_auto_permission_response(&request))
            .is_some()
            && agent_process.lock().await.as_ref().is_some();
        if auto_answerable_permission {
            translated_events
                .retain(|e| !matches!(e, SessionEvent::Status { status, .. } if *status == ah_domain_types::TaskState::Paused));
        }

        // Log and emit translated events
        if !translated_events.is_empty() {
            tracing::debug!(
                session_id = %session_id,
                event_count = translated_events.len(),
                event_types = ?translated_events.iter().map(std::mem::discriminant).collect::<Vec<_>>(),
                "process_agent_line_static: translated to SessionEvents"
            );

            // Emit each translated event to sinks (ToolUse, ToolResult, Thought, etc.)
            // This is CRITICAL: without this, events like ToolResult would be translated
            // but never delivered to subscribers (test harness, task manager socket, etc.)
            for event in translated_events {
                Self::emit_event_static(event, event_buffer, sinks, event_notify, session_id).await;
            }
        }

        // Broadcast raw JSON to subscribers (when broadcast enabled)
        entry.broadcast(line);

        if val.get("result").is_some() || val.get("error").is_some() {
            if let Some(key) = val.get("id").and_then(jsonrpc_id_key) {
                if let Some(sender) = pending_model_requests.lock().await.remove(&key) {
                    let result = if val.get("error").is_some_and(|error| !error.is_null()) {
                        Err(format!(
                            "{} (JSON-RPC code {})",
                            jsonrpc_error_summary(&val)
                                .unwrap_or_else(|| "model selection failed".into()),
                            val.pointer("/error/code").unwrap_or(&Value::Null),
                        ))
                    } else {
                        Ok(())
                    };
                    let _ = sender.send(result);
                }
            }
        }

        if let Some(mut prompt_status) = prompt_status {
            if prompt_status == ah_domain_types::TaskState::Failed {
                let message = prompt_failure_reason(&val);
                {
                    let retryable = retryable_prompt_error(&val);
                    if retryable && !terminate_after_turn.load(Ordering::SeqCst) {
                        // Paused ends this turn without ending the interactive session.
                        prompt_status = ah_domain_types::TaskState::Paused;
                    } else {
                        *turn_failure.lock().await = Some(message.clone());
                    }
                    let event = SessionEvent::Log {
                        level: ah_domain_types::LogLevel::Error,
                        message,
                        tool_execution_id: None,
                        ts: Utc::now(),
                    };
                    entry.add_event(event.clone()).await;
                    Self::emit_event_static(event, event_buffer, sinks, event_notify, session_id)
                        .await;
                }
            }
            if val.get("error").is_none_or(Value::is_null) {
                *turn_failure.lock().await = None;
            }
            entry
                .add_event(SessionEvent::Status {
                    status: prompt_status,
                    ts: Utc::now(),
                })
                .await;
            // A prompt response indicates the active turn reached a stable state.
            // Emit an explicit status update so task cards can transition from Interrupt -> Clear
            // even if providers omit stopReason in translated ACP events.
            Self::emit_event_static(
                SessionEvent::Status {
                    status: prompt_status,
                    ts: Utc::now(),
                },
                event_buffer,
                sinks,
                event_notify,
                session_id,
            )
            .await;

            // Keep lightweight lifecycle state in sync for external consumers.
            let mut session_state = state.lock().await;
            *session_state = match prompt_status {
                ah_domain_types::TaskState::Running => SessionState::Active,
                ah_domain_types::TaskState::Completed
                | ah_domain_types::TaskState::Paused
                | ah_domain_types::TaskState::Cancelled => SessionState::WaitingForInput,
                ah_domain_types::TaskState::Failed => SessionState::Failed,
                _ => *session_state,
            };
            drop(session_state);
            event_notify.notify_waiters();
        }

        // Check for terminal/create interception using the shared module
        // Use the workspace_dir from session config, or fallback to current directory
        let working_dir = workspace_dir
            .as_ref()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));

        let mut executor = terminal_executor.lock().await;
        if let Some(intercept_result) =
            intercept_terminal_create(&val, &mut executor, session_id, &working_dir).await
        {
            match intercept_result {
                Ok(result) => {
                    // Parse the handler_data (which contains SessionEvent as JSON from SessionHandler)
                    // and convert it back to a SessionEvent
                    if let Some(event_json) = result.handler_data {
                        // Convert JSON to SessionEvent::SandboxCommandStarted
                        let event = SessionEvent::SandboxCommandStarted {
                            execution_id: result.execution_id.clone(),
                            command: event_json
                                .get("command")
                                .and_then(|c| c.as_str())
                                .unwrap_or("")
                                .to_string(),
                            cwd: event_json.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from),
                            session_socket_path: event_json
                                .get("session_socket_path")
                                .and_then(|s| s.as_str())
                                .map(PathBuf::from),
                            // Extract shell PID for correlating child process events from the
                            // command-trace shim. When child processes report their parent_pid,
                            // we can match them back to this shell execution.
                            shell_pid: event_json
                                .get("shell_pid")
                                .and_then(|p| p.as_u64())
                                .map(|p| p as u32),
                            ts: Utc::now(),
                        };

                        // Emit the SandboxCommandStarted event
                        Self::emit_event_static(
                            event,
                            event_buffer,
                            sinks,
                            event_notify,
                            session_id,
                        )
                        .await;
                    }

                    // Send terminal/create response back to the agent.
                    // The agent is blocked waiting for this response before it can continue
                    // processing the session/prompt and sending further notifications.
                    if let Some(request_id) = val.get("id") {
                        let response = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "result": {
                                "terminalId": result.execution_id.clone()
                            }
                        });

                        // Send response via agent stdin
                        use futures::SinkExt;
                        let mut process_guard = agent_process.lock().await;
                        if let Some(process) = process_guard.as_mut() {
                            if let Err(err) = process.stdin_writer.send(response.to_string()).await
                            {
                                error!(
                                    session_id = %session_id,
                                    error = %err,
                                    "Failed to send terminal/create response to agent"
                                );
                            } else {
                                debug!(
                                    session_id = %session_id,
                                    terminal_id = %result.execution_id,
                                    "Sent terminal/create response to agent"
                                );
                            }
                        }
                        drop(process_guard);
                    }

                    // Monitor terminal for completion (spawn a task)
                    let execution_id = result.execution_id;
                    let executor_clone = terminal_executor.clone();
                    let event_buffer_clone = event_buffer.clone();
                    let sinks_clone = sinks.clone();
                    let event_notify_clone = event_notify.clone();
                    let session_id_clone = session_id.to_string();
                    tokio::spawn(async move {
                        // Wait for terminal to exit
                        loop {
                            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                            let executor = executor_clone.lock().await;
                            if !executor.is_running(&execution_id).await {
                                break;
                            }
                        }

                        // Get actual exit status and stats from terminal executor
                        let executor = executor_clone.lock().await;
                        let exit_status = executor.get_exit_status(&execution_id).await;
                        let exit_code = exit_status.as_ref().and_then(|s| s.code);

                        // Get output stats (currently None until PassthroughRecorder implements tracking)
                        let stats =
                            executor.get_output_stats(&execution_id).await.unwrap_or(OutputStats {
                                stdout_bytes: 0,
                                stderr_bytes: 0,
                                total_lines: 0,
                                estimated_tokens: None,
                            });

                        // Get captured terminal output before releasing
                        let tool_output = executor.get_output(&execution_id).await;

                        // Emit SandboxCommandCompleted event
                        let event = SessionEvent::SandboxCommandCompleted {
                            execution_id: execution_id.clone(),
                            exit_code,
                            signal: None,
                            stats,
                            pipeline_status: None,
                            ts: Utc::now(),
                        };

                        Self::emit_event_static(
                            event,
                            &event_buffer_clone,
                            &sinks_clone,
                            &event_notify_clone,
                            session_id_clone.as_str(),
                        )
                        .await;

                        // Emit a ToolResult event with the captured terminal output.
                        // This bridges the gap where the mock-agent's terminal streaming
                        // may not produce ToolCallUpdate notifications in time.
                        if !tool_output.is_empty() {
                            let tool_status = if exit_code == Some(0) {
                                ah_domain_types::ToolStatus::Completed
                            } else {
                                ah_domain_types::ToolStatus::Failed
                            };
                            let tool_result_event = SessionEvent::ToolResult {
                                tool_name: String::new(),
                                tool_output,
                                tool_execution_id: execution_id.clone(),
                                status: tool_status,
                                ts: Utc::now(),
                            };
                            Self::emit_event_static(
                                tool_result_event,
                                &event_buffer_clone,
                                &sinks_clone,
                                &event_notify_clone,
                                session_id_clone.as_str(),
                            )
                            .await;
                        }

                        // The ACP terminal lifecycle keeps a completed terminal
                        // valid until the agent explicitly calls
                        // terminal/release. Retain the handle so later
                        // terminal/output and terminal/wait_for_exit requests
                        // can still observe the final output and exit status.
                        drop(executor);
                    });
                }
                Err(err) => {
                    error!(
                        session_id = %session_id,
                        error = %err,
                        "Terminal interceptor failed"
                    );

                    // Send an error response back to the agent so it doesn't hang
                    // waiting for a terminal/create response that will never come.
                    if let Some(request_id) = val.get("id") {
                        let response = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "error": {
                                "code": -32000,
                                "message": format!("terminal/create failed: {}", err)
                            }
                        });

                        use futures::SinkExt;
                        let mut process_guard = agent_process.lock().await;
                        if let Some(process) = process_guard.as_mut() {
                            if let Err(send_err) =
                                process.stdin_writer.send(response.to_string()).await
                            {
                                error!(
                                    session_id = %session_id,
                                    error = %send_err,
                                    "Failed to send terminal/create error response to agent"
                                );
                            }
                        }
                        drop(process_guard);
                    }
                }
            }

            // Release the lock before returning
            drop(executor);

            // Don't process this message further (it's been intercepted)
            return;
        }

        // Release the executor lock if we didn't intercept
        drop(executor);

        // Save original request ID before rewriting (needed for responses)
        let original_request_id = val.get("id").cloned();

        // Rewrite message IDs
        let mut rewriter = message_rewriter.lock().await;
        let modified = rewriter.rewrite_agent_message(&mut val);
        drop(rewriter);

        // `end_turn` completes one ACP turn, not the session. Keep the process and
        // its stdin alive so interactive clients and durable prompt subscribers can
        // dispatch a later prompt. A one-shot owner can explicitly opt into process
        // termination; process lifetime is deliberately the owner's policy decision.
        //
        // A launcher can exit immediately after its final response while a stray
        // descendant keeps the protocol pipes open. In that case stdout alone can
        // never tell the output processor that the authoritative child is gone.
        // Reap that narrow case asynchronously and kill only the remaining process
        // group members. A live launcher is never cancelled merely for ending a turn.
        if let Some(result) = val.get("result") {
            if let Some(stop_reason) =
                result.get("stopReason").or_else(|| result.get("stop_reason"))
            {
                let reason = stop_reason.as_str().unwrap_or("");
                if reason == "end_turn" || reason == "endTurn" || reason == "EndTurn" {
                    let process = agent_process.clone();
                    let ended_session_id = session_id.to_string();
                    if terminate_after_turn.load(Ordering::Acquire) {
                        debug!(
                            session_id = %session_id,
                            stop_reason = %reason,
                            "Received EndTurn response for one-turn ACP session"
                        );
                        let turn_end_terminated = Arc::clone(turn_end_terminated);
                        tokio::spawn(async move {
                            // Forward the Paused turn-boundary event below before
                            // closing the one-turn process and publishing Completed.
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let mut process_guard = process.lock().await;
                            if let Some(process) = process_guard.as_mut() {
                                if let Err(error) = record_turn_end_termination(
                                    process.start_kill_tree(),
                                    &turn_end_terminated,
                                ) {
                                    warn!(
                                        session_id = %ended_session_id,
                                        %error,
                                        "Failed to terminate one-turn ACP process group"
                                    );
                                }
                            }
                        });
                    } else {
                        debug!(
                            session_id = %session_id,
                            stop_reason = %reason,
                            "Received EndTurn response, keeping ACP session available"
                        );
                        tokio::spawn(async move {
                            // Let a launcher that exits directly after writing its response
                            // publish the exit status before checking it.
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            let mut process_guard = process.lock().await;
                            let Some(process) = process_guard.as_mut() else {
                                return;
                            };
                            match process.child.try_wait() {
                                Ok(Some(status)) => {
                                    debug!(
                                        session_id = %ended_session_id,
                                        ?status,
                                        "ACP launcher exited after EndTurn; cleaning remaining process-group members"
                                    );
                                    if let Err(error) = process.start_kill_tree() {
                                        warn!(
                                            session_id = %ended_session_id,
                                            %error,
                                            "Failed to clean ACP process group after launcher exit"
                                        );
                                    }
                                }
                                Ok(None) => {}
                                Err(error) => warn!(
                                    session_id = %ended_session_id,
                                    %error,
                                    "Failed to inspect ACP launcher after EndTurn"
                                ),
                            }
                        });
                    }
                }
            }
        }

        // Check for state changes and handle requests that need responses
        if let Some(method) = val.get("method").and_then(|m| m.as_str()) {
            tracing::trace!(
                session_id = %session_id,
                method = %method,
                "Processing ACP method request"
            );

            // Handle fs/write_text_file requests - auto-respond to unblock agent
            if method == "fs/write_text_file" {
                if let Some(request_id) = &original_request_id {
                    // Actually write the file if possible
                    if let Some(params) = val.get("params") {
                        if let (Some(path_str), Some(content)) = (
                            params.get("path").and_then(|p| p.as_str()),
                            params.get("content").and_then(|c| c.as_str()),
                        ) {
                            // SSH-Remote-Sessions M12 (fs-write routing): in a
                            // remote in-place session this writer process does NOT
                            // carry the FS-interpose shim, so a local write would
                            // leak onto THIS host's disk. Route to the remote
                            // command-exec service so the agent's edit lands on the
                            // REMOTE filesystem view (see `write_remote_text_file`).
                            //
                            // The socket honors the session-held `CommandRedirect`
                            // first, then falls back to `AH_REMOTE_COMMAND_EXEC_SOCKET`
                            // — resolved from the same executor slot the agent's
                            // `terminal/create` commands use, keeping fs-writes on
                            // the same filesystem view.
                            let redirect_socket = {
                                let handle =
                                    terminal_executor.lock().await.command_redirect_handle();
                                crate::terminal_executor::resolve_remote_command_exec_socket(
                                    &handle,
                                )
                            };
                            if let Some(socket) = redirect_socket {
                                match write_remote_text_file(&socket, path_str, content).await {
                                    Ok(()) => {
                                        debug!(session_id = %session_id, path = %path_str, socket = %socket.display(), "Wrote file on remote host");
                                    }
                                    Err(e) => {
                                        tracing::error!(
                                            session_id = %session_id,
                                            path = %path_str,
                                            socket = %socket.display(),
                                            error = %format!("{e:#}"),
                                            "Failed to write file on remote host"
                                        );
                                    }
                                }
                            } else {
                                match write_acp_text_file(workspace_dir, path_str, content) {
                                    Ok(full_path) => {
                                        debug!(session_id = %session_id, path = %full_path.display(), "Wrote file");
                                    }
                                    Err(e) => {
                                        let full_path =
                                            resolve_acp_file_path(workspace_dir, path_str);
                                        tracing::error!(
                                            session_id = %session_id,
                                            path = %full_path.display(),
                                            error = %e,
                                            workspace_dir = ?workspace_dir,
                                            "Failed to write file"
                                        );
                                    }
                                }
                            }
                        }
                    }

                    // Send success response
                    let response = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {}
                    });

                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        let _ = process.stdin_writer.send(response.to_string()).await;
                    }
                    drop(process_guard);
                }
            }

            // Handle fs/read_text_file requests - auto-respond to unblock agent
            if method == "fs/read_text_file" {
                if let Some(request_id) = &original_request_id {
                    // Read the file content if possible
                    let content = if let Some(params) = val.get("params") {
                        if let Some(path_str) = params.get("path").and_then(|p| p.as_str()) {
                            // SSH-Remote-Sessions M12 (fs-read routing): in a
                            // remote session the agent's file view lives on the
                            // REMOTE host; a local read would return stale/missing
                            // content. Route to the remote command-exec service so
                            // the read reflects the same filesystem view the
                            // agent's writes and commands act on.
                            //
                            // Same precedence as the write path: session-held
                            // `CommandRedirect` first, then the
                            // `AH_REMOTE_COMMAND_EXEC_SOCKET` env var.
                            let redirect_socket = {
                                let handle =
                                    terminal_executor.lock().await.command_redirect_handle();
                                crate::terminal_executor::resolve_remote_command_exec_socket(
                                    &handle,
                                )
                            };
                            if let Some(socket) = redirect_socket {
                                match read_remote_text_file(&socket, path_str).await {
                                    Ok(content) => {
                                        debug!(session_id = %session_id, path = %path_str, socket = %socket.display(), "Read file from remote host");
                                        content
                                    }
                                    Err(e) => {
                                        debug!(session_id = %session_id, path = %path_str, err = %format!("{e:#}"), "Failed to read file from remote host");
                                        String::new()
                                    }
                                }
                            } else {
                                // Resolve relative paths against the workspace
                                // directory. Essential for `in_place` working copy
                                // mode where the agent sends relative paths.
                                let path = std::path::Path::new(path_str);
                                let full_path = if path.is_relative() {
                                    workspace_dir
                                        .as_ref()
                                        .cloned()
                                        .or_else(|| std::env::current_dir().ok())
                                        .unwrap_or_else(|| PathBuf::from("/"))
                                        .join(path)
                                } else {
                                    path.to_path_buf()
                                };
                                match std::fs::read_to_string(&full_path) {
                                    Ok(content) => {
                                        debug!(session_id = %session_id, path = %full_path.display(), "Read file");
                                        content
                                    }
                                    Err(e) => {
                                        debug!(session_id = %session_id, path = %full_path.display(), err = %e, "Failed to read file");
                                        String::new()
                                    }
                                }
                            }
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    };

                    // Send response with file content
                    let response = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {
                            "content": content
                        }
                    });

                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        let _ = process.stdin_writer.send(response.to_string()).await;
                    }
                    drop(process_guard);
                }
            }

            if method == "session/request_permission" {
                *state.lock().await = SessionState::WaitingForInput;

                // A session that holds permission requests parks the gate as a
                // question a person answers (`agent_question`, its options the
                // gate's, each with its permission kind) and answers the agent
                // only when that answer comes (`AcpAgentSession::answer_held_permission`).
                let mut held = false;
                if entry.held_permissions().holding() {
                    if let Some(request_id) = &original_request_id {
                        let key = format!(
                            "{session_id}:permission:{}",
                            jsonrpc_id_key(request_id).unwrap_or_default()
                        );
                        let options = val
                            .pointer("/params/options")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let question_options: Vec<ah_domain_types::SessionAgentQuestionOption> =
                            options
                                .iter()
                                .filter_map(|option| {
                                    serde_json::from_value(serde_json::json!({
                                        "id": option.get("optionId"),
                                        "label": option.get("name").or_else(|| option.get("optionId")),
                                        "permission": option.get("kind"),
                                    }))
                                    .ok()
                                })
                                .collect();
                        let prompt = val
                            .pointer("/params/toolCall/title")
                            .and_then(Value::as_str)
                            .unwrap_or("Allow this tool call?")
                            .to_string();
                        entry.held_permissions().hold(crate::session_entry::HeldPermission {
                            key: key.clone(),
                            request_id: request_id.clone(),
                            options,
                        });
                        let event = SessionEvent::AgentQuestion {
                            request: key,
                            kind: ah_domain_types::SessionAgentQuestionKind::Confirmation,
                            prompt,
                            options: question_options,
                            ts: chrono::Utc::now(),
                        };
                        Self::emit_event_static(
                            event,
                            event_buffer,
                            sinks,
                            event_notify,
                            session_id,
                        )
                        .await;
                        held = true;
                    }
                }

                // Auto-respond to permission requests to unblock the agent.
                // In a real TUI, this would prompt the user. For tests/headless mode,
                // we auto-approve.
                //
                // Two things must be right or the agent treats the response as a
                // refusal ("User refused permission to run tool") and never runs its
                // tool command:
                //   1. The ACP `RequestPermissionOutcome` is a tagged enum: an
                //      approval is `{"outcome": "selected", "optionId": "<id>"}` — a
                //      bare `{"optionId": …}` is NOT a valid outcome.
                //   2. The `optionId` must be one the agent actually OFFERED. The
                //      offered ids are agent-specific (claude-agent-acp 0.52 offers
                //      `allow_always` / `allow` / `reject`, NOT `allow_once`), so a
                //      hardcoded `allow_once` selects a non-existent option and is
                //      rejected. We therefore pick the offered option whose `kind`
                //      is an allow-variant (`allow_once` preferred, else
                //      `allow_always`), reading it from the request's `options`.
                // Schema: vendor/agent-client-protocol-schema RequestPermissionOutcome.
                // Use the ORIGINAL request ID (before rewriting) for the response.
                if let (false, Some(request_id), Some((result_body, is_question))) = (
                    held,
                    &original_request_id,
                    Self::build_auto_permission_response(&val),
                ) {
                    // qwen-code surfaces its genuine `ask_user_question` over this
                    // SAME `session/request_permission` request (its toolCall
                    // carries `rawInput.questions`), NOT as a plain approval gate.
                    // When that is the case, answer it with the selected option(s)
                    // in a top-level `answers` map so the choice round-trips (a
                    // bare allow outcome records EMPTY answers) — verified
                    // first-hand against qwen-code 0.14.5. Otherwise fall through
                    // to the normal tool-approval allow-option path unchanged.
                    let response = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": result_body
                    });

                    // Send response via agent stdin
                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        if let Err(err) = process.stdin_writer.send(response.to_string()).await {
                            error!(
                                session_id = %session_id,
                                error = %err,
                                "Failed to send permission response to agent"
                            );
                        } else {
                            debug!(
                                session_id = %session_id,
                                is_question,
                                "Sent auto-approval permission response"
                            );
                            // Update state back to Active since we auto-approved
                            *state.lock().await = SessionState::Active;
                        }
                    }
                    drop(process_guard);
                }
            }

            // Handle grok's agent-initiated question tool (`_x.ai/ask_user_question`).
            //
            // Grok Build surfaces its genuine `ask_user_question` tool over ACP as
            // a CUSTOM JSON-RPC request (`_x.ai/ask_user_question`), NOT as
            // `session/request_permission` — verified first-hand against grok
            // 0.2.82. It BLOCKS on the client's response; `--always-approve`
            // auto-approves tool *execution* but does NOT self-answer questions.
            // Without a client answer grok fails the tool with "Client returned an
            // invalid response to user question" and the turn never reaches the
            // post-answer tool call.
            //
            // Response schema and answer construction: see
            // [`Self::build_question_answer`]. We auto-select the FIRST offered
            // option (grok places the recommended option first, matching the
            // scenario/capability convention). This mirrors the auto-approval
            // policy used for `session/request_permission` above: a real
            // interactive TUI would prompt the user.
            if method == "_x.ai/ask_user_question" {
                *state.lock().await = SessionState::WaitingForInput;

                if let Some(request_id) = &original_request_id {
                    // Fall back to an empty-but-`accepted` outcome if the request
                    // somehow carries no answerable options, so grok still unblocks
                    // rather than failing the tool.
                    let outcome = Self::build_question_answer(&val).unwrap_or_else(|| {
                        serde_json::json!({
                            "outcome": "accepted",
                            "answers": serde_json::Map::new(),
                        })
                    });
                    let response = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": outcome,
                    });

                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        if let Err(err) = process.stdin_writer.send(response.to_string()).await {
                            error!(
                                session_id = %session_id,
                                error = %err,
                                "Failed to send ask_user_question answer to agent"
                            );
                        } else {
                            debug!(
                                session_id = %session_id,
                                "Sent auto-answer to grok ask_user_question"
                            );
                            *state.lock().await = SessionState::Active;
                        }
                    }
                    drop(process_guard);
                }
            }

            // Handle terminal/output requests - return terminal output and completion status.
            // The output is captured by TerminalCommandExecutor via an output buffer
            // that is populated in real-time as the command runs.
            if method == "terminal/output" {
                debug!(
                    session_id = %session_id,
                    "Handling terminal/output request"
                );
                if let Some(request_id) = &original_request_id {
                    let terminal_id = val
                        .get("params")
                        .and_then(|p| p.get("terminalId"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("");

                    let executor = terminal_executor.lock().await;
                    let is_running = executor.is_running(terminal_id).await;
                    let exit_status = executor.get_exit_status(terminal_id).await;
                    let output = executor.get_output(terminal_id).await;
                    drop(executor);

                    // Build exit_status for the response if terminal has exited
                    let exit_status_json = if !is_running {
                        if let Some(status) = exit_status {
                            Some(serde_json::json!({
                                "exitCode": status.code
                            }))
                        } else {
                            // Terminal finished but no exit status available
                            Some(serde_json::json!({
                                "exitCode": null
                            }))
                        }
                    } else {
                        None
                    };

                    let response = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {
                            "output": output,
                            "truncated": false,
                            "isComplete": !is_running,
                            "exitStatus": exit_status_json
                        }
                    });

                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        let _ = process.stdin_writer.send(response.to_string()).await;
                        debug!(
                            session_id = %session_id,
                            terminal_id = %terminal_id,
                            output_len = output.len(),
                            is_complete = !is_running,
                            "Sent terminal/output response"
                        );
                    }
                    drop(process_guard);
                }
            }

            // Handle terminal/wait_for_exit requests - wait for terminal to
            // complete and return its exit status.
            //
            // The method name is snake_case per the ACP schema
            // (`TERMINAL_WAIT_FOR_EXIT_METHOD_NAME = "terminal/wait_for_exit"`,
            // vendor/agent-client-protocol-schema/rust/client.rs:587). The
            // previous camelCase `"terminal/waitForExit"` never matched, so real
            // delegating agents (claude-agent-acp, goose) that call
            // `terminal/wait_for_exit` blocked forever waiting for a reply.
            if method == "terminal/wait_for_exit" {
                debug!(
                    session_id = %session_id,
                    "Handling terminal/wait_for_exit request"
                );
                if let Some(request_id) = &original_request_id {
                    let terminal_id = val
                        .get("params")
                        .and_then(|p| p.get("terminalId"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();

                    let request_id_clone = request_id.clone();
                    let terminal_executor_clone = terminal_executor.clone();
                    let agent_process_clone = agent_process.clone();
                    let session_id_clone = session_id.to_string();

                    // Spawn a task to wait for the terminal to exit
                    tokio::spawn(async move {
                        // Poll until terminal is not running
                        loop {
                            let executor = terminal_executor_clone.lock().await;
                            if !executor.is_running(&terminal_id).await {
                                break;
                            }
                            drop(executor);
                            tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
                        }

                        // Get exit status
                        let executor = terminal_executor_clone.lock().await;
                        let exit_status = executor.get_exit_status(&terminal_id).await;
                        drop(executor);

                        let exit_code = exit_status.as_ref().and_then(|s| s.code);

                        // WaitForTerminalExitResponse flattens `TerminalExitStatus`
                        // via `#[serde(flatten)]`, so `exitCode` and `signal` are
                        // TOP-LEVEL result fields — NOT nested under `exitStatus`.
                        // Verified against acp-specs schema.json
                        // `WaitForTerminalExitResponse` (top-level `exitCode` +
                        // `signal` properties) and
                        // vendor/agent-client-protocol-schema/rust/client.rs:470
                        // (`#[serde(flatten)] pub exit_status: TerminalExitStatus`),
                        // which is the exact type the acp-rust-sdk client
                        // deserializes. Our `ExitStatus` has no signal, so `signal`
                        // is always null.
                        let response = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request_id_clone,
                            "result": {
                                "exitCode": exit_code,
                                "signal": serde_json::Value::Null
                            }
                        });

                        use futures::SinkExt;
                        let mut process_guard = agent_process_clone.lock().await;
                        if let Some(process) = process_guard.as_mut() {
                            let _ = process.stdin_writer.send(response.to_string()).await;
                            debug!(
                                session_id = %session_id_clone,
                                terminal_id = %terminal_id,
                                exit_code = ?exit_code,
                                "Sent terminal/wait_for_exit response"
                            );
                        }
                    });
                }
            }

            // Handle terminal/release requests. Per the ACP schema the response
            // is an empty object (`ReleaseTerminalResponse` has only an optional
            // `_meta`; vendor/agent-client-protocol-schema/rust/client.rs:422).
            // Releasing frees terminal state so the id can no longer be used.
            if method == "terminal/release" {
                if let Some(request_id) = &original_request_id {
                    let terminal_id = val
                        .get("params")
                        .and_then(|p| p.get("terminalId"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();

                    let release_result = {
                        let mut executor = terminal_executor.lock().await;
                        executor.release(&terminal_id).await
                    };

                    // An empty `ReleaseTerminalResponse` tells the Agent the id
                    // is gone AND its command was retired. Release now reports
                    // unconfirmed cleanup, so that acknowledgement must not be
                    // sent for a terminal whose ownership was retained.
                    let response = match &release_result {
                        Ok(()) => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "result": {}
                        }),
                        Err(error) => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "error": {
                                "code": -32000,
                                "message": format!("terminal/release failed: {error}")
                            }
                        }),
                    };

                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        let _ = process.stdin_writer.send(response.to_string()).await;
                        match &release_result {
                            Ok(()) => debug!(
                                session_id = %session_id,
                                terminal_id = %terminal_id,
                                "Sent terminal/release response"
                            ),
                            Err(error) => warn!(
                                session_id = %session_id,
                                terminal_id = %terminal_id,
                                error = %error,
                                "Sent terminal/release error response"
                            ),
                        }
                    }
                    drop(process_guard);
                }
            }

            // Handle terminal/kill requests. Per the ACP schema the response is
            // an empty object (`KillTerminalCommandResponse`;
            // vendor/agent-client-protocol-schema/rust/client.rs:446). Unlike
            // release, kill terminates the child but KEEPS the terminal so a
            // later terminal/output / terminal/wait_for_exit still returns the
            // recorded exit status.
            if method == "terminal/kill" {
                if let Some(request_id) = &original_request_id {
                    let terminal_id = val
                        .get("params")
                        .and_then(|p| p.get("terminalId"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();

                    // Clone the retained terminal handle under the executor lock,
                    // then release that lock before shutdown/finalization. This
                    // keeps output, release, and unrelated terminal operations
                    // available while this request waits for confirmed completion.
                    let terminal = {
                        let executor = terminal_executor.lock().await;
                        executor.get_terminal(&terminal_id).await
                    };
                    let kill_result = match terminal {
                        Some(terminal) => terminal.kill().await,
                        None => Err(anyhow::anyhow!("Terminal {terminal_id} does not exist")),
                    };

                    let response = match &kill_result {
                        Ok(_) => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "result": {}
                        }),
                        Err(error) => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "error": {
                                "code": -32000,
                                "message": format!("terminal/kill failed: {error}")
                            }
                        }),
                    };

                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        let _ = process.stdin_writer.send(response.to_string()).await;
                        match kill_result {
                            Ok(exit_status) => debug!(
                                session_id = %session_id,
                                terminal_id = %terminal_id,
                                exit_code = ?exit_status.code,
                                "Sent confirmed terminal/kill response"
                            ),
                            Err(error) => warn!(
                                session_id = %session_id,
                                terminal_id = %terminal_id,
                                error = %error,
                                "Sent terminal/kill error response"
                            ),
                        }
                    }
                    drop(process_guard);
                }
            }

            // JSON-RPC method-not-found fallback (Gap C). If this message is a
            // REQUEST (has both an `id` and a `method`) whose method matched none
            // of the handlers above, reply with error -32601 so a genuinely
            // delegating agent never hangs waiting for a response to a method we
            // don't implement.
            //
            // We must NOT error on:
            //   * responses  — they carry `result`/`error` and no `method` (so
            //     they never enter this `if let Some(method)` block at all), and
            //   * notifications — requests without an `id`; `original_request_id`
            //     is `None` for those, so the guard below skips them.
            //
            // `terminal/create` is handled and returned earlier via
            // `intercept_terminal_create`, so it never reaches here.
            const HANDLED_METHODS: &[&str] = &[
                "fs/write_text_file",
                "fs/read_text_file",
                "session/request_permission",
                "_x.ai/ask_user_question",
                "terminal/create",
                "terminal/output",
                "terminal/wait_for_exit",
                "terminal/release",
                "terminal/kill",
            ];
            if let Some(request_id) = &original_request_id {
                if !HANDLED_METHODS.contains(&method) {
                    warn!(
                        session_id = %session_id,
                        method = %method,
                        "Unhandled ACP request method; replying with -32601 method-not-found"
                    );
                    let response = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "error": {
                            "code": -32601,
                            "message": format!("Method not found: {method}")
                        }
                    });

                    use futures::SinkExt;
                    let mut process_guard = agent_process.lock().await;
                    if let Some(process) = process_guard.as_mut() {
                        let _ = process.stdin_writer.send(response.to_string()).await;
                    }
                    drop(process_guard);
                }
            }
        }

        // Emit RawAcpMessage event for passthrough (always preserved for consumers)
        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: if modified {
                serde_json::to_string(&val).unwrap_or_else(|_| line.to_string())
            } else {
                line.to_string()
            },
            method: val.get("method").and_then(|m| m.as_str()).map(|s| s.to_string()),
            session_id: Some(session_id.to_string()),
            ts: Utc::now(),
        };

        Self::emit_event_static(raw_event, event_buffer, sinks, event_notify, session_id).await;

        // Note: Translated events (ToolUse, ToolResult, Thought, etc.) are now emitted
        // early in the function (after add_message_with_translation) to ensure they're
        // delivered even when early returns occur (e.g., terminal/create interception).
    }

    /// Emit an event (either buffer or push to sinks).
    async fn emit_event(&self, event: SessionEvent) {
        Self::emit_event_static(
            event,
            &self.event_buffer,
            &self.sinks,
            &self.event_notify,
            self.entry.session_id(),
        )
        .await;
    }

    /// Emit an event (static version for spawn).
    async fn emit_event_static(
        event: SessionEvent,
        event_buffer: &Arc<Mutex<VecDeque<SessionEvent>>>,
        sinks: &SinkList,
        event_notify: &Arc<Notify>,
        session_id: &str,
    ) {
        let mut sinks_guard = sinks.lock().await;

        if sinks_guard.is_empty() {
            // Pull mode: buffer the event
            event_buffer.lock().await.push_back(event);
            event_notify.notify_waiters();
        } else {
            // Push mode: forward to sinks
            let mut i = 0;
            while i < sinks_guard.len() {
                if !sinks_guard[i].on_event(session_id, &event) {
                    // Sink returned false - detach it
                    sinks_guard.remove(i);
                } else {
                    i += 1;
                }
            }
        }
    }
}

fn jsonrpc_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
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

/// Map a PromptResponse `stopReason` string to a `TaskState`.
///
/// Turn-complete reasons map to `Paused` (not `Completed`!) because the agent
/// is still alive and can be re-prompted. `Completed` is a sticky final state
/// in the TUI that blocks all subsequent transitions, so using it here would
/// prevent the dashboard card from transitioning back to `Running` on reprompt.
///
/// `Completed`/`Failed` are reserved for truly terminal events like agent
/// process exit (see `spawn_output_processor`).
fn stop_reason_to_task_state(value: &str) -> ah_domain_types::TaskState {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        "tooluse" => ah_domain_types::TaskState::Running,
        "cancelled" | "canceled" => ah_domain_types::TaskState::Cancelled,
        // Turn-complete: agent is idle but repromptable → Paused.
        "endturn" | "maxtokens" | "maxturnrequests" | "refusal" | "completed" | "contextlimit"
        | "stopsequence" => ah_domain_types::TaskState::Paused,
        // Unknown stop reasons: treat as turn-complete to avoid stuck Running cards.
        _ => ah_domain_types::TaskState::Paused,
    }
}

/// Extract the message-level `stopReason` from a prompt response result object.
///
/// Only checks the top-level `stopReason` / `stop_reason` field in the given
/// value.  The previous recursive implementation would find `stopReason` inside
/// content blocks (e.g. `tool_use` metadata), causing prompt responses with
/// nested tool-call stop reasons to be classified as `Running` instead of
/// `Completed`.
fn find_stop_reason(value: &Value) -> Option<String> {
    let map = value.as_object()?;
    map.get("stopReason")
        .or_else(|| map.get("stop_reason"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

fn task_state_from_prompt_response(response: &Value) -> ah_domain_types::TaskState {
    if response.get("error").is_some_and(|value| !value.is_null()) {
        return ah_domain_types::TaskState::Failed;
    }

    if let Some(stop_reason) = response.get("result").and_then(find_stop_reason) {
        return stop_reason_to_task_state(&stop_reason);
    }

    // Prompt response IDs correspond to completed turn requests. If stopReason is absent,
    // default to Paused (idle, repromptable). Using Completed here would lock the TUI
    // card into a sticky final state that blocks subsequent Running transitions on reprompt.
    ah_domain_types::TaskState::Paused
}

async fn take_pending_prompt_response_status(
    message: &Value,
    pending_prompt_request_ids: &Arc<Mutex<HashSet<String>>>,
) -> Option<ah_domain_types::TaskState> {
    let is_response = message.get("result").is_some() || message.get("error").is_some();
    if !is_response {
        return None;
    }

    let id_key = message.get("id").and_then(jsonrpc_id_key)?;

    let should_consume = {
        let mut pending = pending_prompt_request_ids.lock().await;
        let removed = pending.remove(&id_key);
        if !removed {
            debug!(
                response_id = %id_key,
                pending_ids = ?pending.iter().collect::<Vec<_>>(),
                "Response id not in pending prompt set (not a prompt response)"
            );
        }
        removed
    };

    if should_consume {
        let state = task_state_from_prompt_response(message);
        let stop_reason = message
            .get("result")
            .and_then(find_stop_reason)
            .unwrap_or_else(|| "<absent>".to_string());
        info!(
            response_id = %id_key,
            stop_reason = %stop_reason,
            task_state = ?state,
            "Prompt response matched — deterministic idle/active transition"
        );
        Some(state)
    } else {
        None
    }
}

/// Cleanup implementation for AcpAgentSession.
///
/// When the session is dropped, we ensure it's properly removed from any
/// shared process it might be using. This is important for resource tracking
/// and idle timeout management in the shared process pool.
impl Drop for AcpAgentSession {
    fn drop(&mut self) {
        if let Some(ref shared_process) = self.shared_process {
            // Remove session from shared process
            // We spawn a task because Drop cannot be async
            let session_id = self.entry.session_id().to_string();
            let shared_process = shared_process.clone();
            tokio::spawn(async move {
                let is_last = shared_process.remove_session(&session_id).await;
                debug!(
                    session_id = %session_id,
                    is_last_session = is_last,
                    "Session dropped, removed from shared process"
                );
            });
        }
    }
}

impl AgentActivitySource<SessionEvent> for AcpAgentSession {
    fn session_id(&self) -> &str {
        self.entry.session_id()
    }

    fn state(&self) -> SessionState {
        // Use try_lock for non-async context
        // This is safe because state is only updated from the output processor task
        self.entry
            .state_handle()
            .try_lock()
            .map(|g| *g)
            .unwrap_or(SessionState::Created)
    }

    fn wait_for_events(&self) -> impl std::future::Future<Output = bool> + Send {
        let ended = self.ended.clone();
        let event_buffer = self.event_buffer.clone();
        let event_notify = self.event_notify.clone();

        async move {
            loop {
                // Register before checking the buffer and terminal flag. This
                // makes the condition-variable pattern atomic with respect to
                // `notify_waiters()` and prevents a fast ACP response from
                // leaving the consumer asleep after both conditions changed.
                let notified = event_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                // Check if events are available (drain buffer before considering ended)
                if !event_buffer.lock().await.is_empty() {
                    return true;
                }

                // Check if ended
                if *ended.lock().await {
                    return false;
                }

                // Wait for the notification registered before the condition checks.
                notified.await;
            }
        }
    }

    fn poll_event(&mut self) -> Option<SessionEvent> {
        // Non-async poll - use try_lock
        self.event_buffer.try_lock().ok()?.pop_front()
    }

    fn attach_sink(&mut self, sink: Box<dyn AgentActivitySink<SessionEvent>>) {
        // Use try_lock for non-async context
        if let Ok(mut sinks) = self.sinks.try_lock() {
            sinks.push(sink);
        }
    }

    fn detach_sinks(&mut self) {
        // Use try_lock for non-async context
        if let Ok(mut sinks) = self.sinks.try_lock() {
            sinks.clear();
        }
    }

    fn is_ended(&self) -> bool {
        // Use try_lock for non-async context
        self.ended.try_lock().map(|g| *g).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableWaitWithOutput;
    use serde_json::json;
    use std::io::Write as _;
    // `StdCommand` (line 4242) and `Instant` (line 3725) are only used
    // by `#[cfg(unix)]` tests below.
    #[cfg(unix)]
    use std::process::Command as StdCommand;
    use std::process::Stdio;
    #[cfg(unix)]
    use std::time::Instant;
    use tokio::process::Command;
    use tokio_util::codec::FramedWrite;

    fn unique_acp_test_log(test_name: &str) -> PathBuf {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-agents");
        std::fs::create_dir_all(&log_dir).expect("create ah-agents test log directory");
        log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()))
    }

    fn append_test_log(log_path: &PathBuf, line: impl AsRef<str>) {
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .unwrap_or_else(|error| panic!("open test log {}: {error}", log_path.display()));
        writeln!(log, "{}", line.as_ref())
            .unwrap_or_else(|error| panic!("write test log {}: {error}", log_path.display()));
    }

    struct AcpRegressionLog {
        path: PathBuf,
    }

    impl AcpRegressionLog {
        fn new(path: PathBuf) -> Self {
            Self { path }
        }
    }

    impl Drop for AcpRegressionLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// Verifies default session config has expected protocol version and PTY size.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_default() {
        let config = AcpSessionConfig::default();
        assert_eq!(config.protocol_version, 1);
        assert_eq!(config.pty_cols, 120);
        assert_eq!(config.pty_rows, 40);
    }

    /// A short-lived command can finish before an ACP client executes the
    /// rewritten follower command. Preserve the session-level grace setting so
    /// that follower still has time to attach and replay the recorder backlog.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_socket_grace_period_reaches_terminal_executor() {
        let log_path = unique_acp_test_log("session-socket-grace-period");
        let expected = Duration::from_millis(2_750);
        let session = AcpAgentSession::new(
            "grace-period-session".to_string(),
            AcpSessionConfig {
                session_socket_grace_period_ms: expected.as_millis() as u64,
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| {
            panic!(
                "construct ACP session with configured follower grace period: {error}; log={}",
                log_path.display()
            )
        });

        let executor = session.entry.executor();
        let actual = executor.lock().await.session_socket_grace_period();
        append_test_log(
            &log_path,
            format!("configured={expected:?} terminal_executor={actual:?}"),
        );
        assert_eq!(
            actual,
            expected,
            "ACP session dropped its configured follower grace period; log={}",
            log_path.display()
        );
    }

    /// cursor-agent surfaces its shell command over `session/request_permission`
    /// with `toolCall.title` set to the BACKTICK-WRAPPED command. The allowlist
    /// populator must strip the surrounding backticks so the inserted entry matches
    /// the actual (unwrapped) exec — otherwise cursor's command never routes to the
    /// remote command-exec service and the marker leaks locally (RA-Cursor).
    #[test]
    #[serial_test::parallel(env)]
    fn cursor_request_permission_backtick_title_is_allowlisted_unwrapped() {
        use std::sync::{Arc, Mutex};
        let list: ah_command_trace_server::SharedAllowlist =
            Arc::new(Mutex::new(ah_cmdtrace_allowlist::Allowlist::new()));
        let cmd = "printf 'edit+command marker %s answer=allow-once\\n' \
                   \"$AH_REMOTE_EXEC_NONCE\" > 'm12_marker.txt'; cat 'm12_marker.txt'";
        let line = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s",
                "toolCall": {
                    "toolCallId": "ra-cursor",
                    "kind": "execute",
                    "status": "pending",
                    // cursor wraps the command in a single pair of backticks.
                    "title": format!("`{cmd}`"),
                },
                "options": [
                    {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"},
                ]
            }
        })
        .to_string();

        AcpAgentSession::maybe_append_allowlisted_command(Some(&list), &line);

        let guard = list.lock().unwrap();
        // The UNWRAPPED command is allowlisted, so cursor's re-wrapped bash-harness
        // exec (which contains the same normalized body) matches and routes remote.
        assert!(
            guard.command_is_allowed(cmd),
            "unwrapped cursor command must be allowlisted"
        );
        // The backtick-wrapped literal must NOT be what was stored (it would not
        // match the real exec after quote/space normalization keeps the backticks).
        assert!(
            !guard.contains_signature(&format!("`{cmd}`")),
            "the stored entry must be the unwrapped command, not the backticked title"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn jsonrpc_error_summary_includes_message_and_data() {
        let value = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "error": {
                "code": -32602,
                "message": "Invalid params",
                "data": "invalid session id"
            }
        });

        assert_eq!(
            jsonrpc_error_summary(&value).as_deref(),
            Some("Invalid params: \"invalid session id\"")
        );
    }

    /// Retryability comes from the bridge's structured fields, not from digits
    /// or words that happen to appear in a message. A usage limit is permanent
    /// for the session even when the SDK files it under `rate_limit`.
    ///
    /// The usage-limit messages are the real ones: Claude Code's as bundled in
    /// claude-agent-acp 0.52.0 (its rate-limit message builder and its own
    /// usage-limit prefix list), wrapped as the bridge sends them —
    /// `RequestError.internalError({errorKind}, result)`, whose message is
    /// `Internal error: <result>` — and Codex's
    /// (`codex-rs/protocol/src/error.rs`, `UsageLimitReachedError`).
    #[test]
    #[serial_test::parallel(env)]
    fn prompt_error_retryability_uses_structured_codes() {
        let error = |code: i64, message: &str, data: Option<Value>| {
            let mut error = json!({"code": code, "message": message});
            if let Some(data) = data {
                error["data"] = data;
            }
            json!({"jsonrpc": "2.0", "id": 4, "error": error})
        };
        let kind = |kind: &str| Some(json!({"errorKind": kind}));
        let claude = |result: &str| {
            error(
                -32603,
                &format!("Internal error: {result}"),
                kind("rate_limit"),
            )
        };
        let mut cases = vec![
            (
                "server throttle",
                claude(
                    "API Error: Server is temporarily limiting requests (not your usage limit) \u{b7} Rate limited",
                ),
                true,
            ),
            (
                "API-key 429",
                claude(
                    "API Error: Request rejected (429) \u{b7} this may be a temporary capacity issue.",
                ),
                true,
            ),
            (
                "model under load",
                claude("Opus is experiencing high load, please use /model to switch to Sonnet"),
                true,
            ),
            (
                "server error",
                error(-32603, "Internal error: Overloaded", kind("server_error")),
                true,
            ),
            (
                "ACP request cancelled",
                error(-32800, "Request cancelled", None),
                true,
            ),
            (
                "billing",
                error(-32603, "Credit balance is too low", kind("billing_error")),
                false,
            ),
            (
                "auth",
                error(-32603, "Invalid API key", kind("authentication_failed")),
                false,
            ),
            (
                "token count",
                error(
                    -32603,
                    "prompt is 205429 tokens long",
                    kind("invalid_request"),
                ),
                false,
            ),
            (
                "bare 429 text",
                error(-32000, "429 rate limit", None),
                false,
            ),
            (
                "network text",
                error(-32603, "network unreachable", None),
                false,
            ),
            (
                "Codex usage limit",
                error(
                    -32603,
                    "Internal error: You've hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/codex/settings/usage to purchase more credits or try again at Oct 18th, 2026 3:00 PM.",
                    None,
                ),
                false,
            ),
        ];
        for (limit, result) in USAGE_LIMITS {
            cases.push((limit, claude(result), false));
        }
        for (case, value, retryable) in cases {
            assert_eq!(retryable_prompt_error(&value), retryable, "{case}: {value}");
        }
    }

    /// Usage-limit results Claude Code produces for a rejected request, as
    /// built by the CLI bundled in claude-agent-acp 0.52.0. Each is reported
    /// with `errorKind: "rate_limit"` and none can succeed before its reset.
    const USAGE_LIMITS: [(&str, &str); 8] = [
        (
            "session limit",
            "You've hit your session limit \u{b7} resets 3pm (Europe/Sofia)",
        ),
        (
            "weekly limit",
            "You've hit your weekly limit \u{b7} resets Oct 18, 9am (Europe/Sofia)",
        ),
        (
            "Opus limit",
            "You've hit your Opus limit \u{b7} resets Oct 18, 9am (Europe/Sofia)",
        ),
        ("limit", "You've hit your limit"),
        (
            "out of usage credits",
            "You're out of usage credits. /model to switch models.",
        ),
        (
            "1M context credits",
            "API Error: Usage credits required for 1M context \u{b7} run /usage-credits to turn them on, or /model to switch to standard context",
        ),
        (
            "monthly spend limit",
            "You've hit your monthly spend limit \u{b7} raise it at claude.ai/settings/usage",
        ),
        (
            "model credits",
            "Fable 5 requires usage credits. /model to switch models.",
        ),
    ];

    /// A failed turn's reason names the usage limit, and its reset time when
    /// the provider gives one, without the JSON-RPC wrapping around it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_usage_limit_failure_names_the_limit_and_its_reset() {
        let value = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "error": {
                "code": -32603,
                "message": format!("Internal error: {}", USAGE_LIMITS[0].1),
                "data": {"errorKind": "rate_limit"},
            },
        });
        assert_eq!(
            prompt_failure_reason(&value),
            "Usage limit reached: You've hit your session limit \u{b7} resets 3pm (Europe/Sofia)"
        );
        let other = json!({"error": {"code": -32603, "message": "Internal error: boom"}});
        assert_eq!(prompt_failure_reason(&other), "Internal error: boom");
        assert_eq!(
            prompt_failure_reason(&json!({"error": null})),
            "agent reported a failed turn"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn headless_auth_selection_requires_known_method_and_matching_credential() {
        let log_path = unique_acp_test_log("acp-headless-auth-selection");
        let methods = json!([
            {
                "id": "cursor_login",
                "name": "Cursor Login",
                "description": "Authenticate using existing Cursor login credentials"
            },
            {
                "id": "copilot-login",
                "name": "Copilot Login",
                "_meta": {"terminal-auth": {"command": ["copilot", "login"]}}
            },
            {"id": "openai-api-key", "name": "OpenAI API key"}
        ]);
        let methods = methods.as_array().expect("auth method array");

        let cursor_only = select_headless_auth_method(methods, |key| {
            key == "CURSOR_AUTH_TOKEN" || key == "CURSOR_API_KEY"
        });
        let no_credentials = select_headless_auth_method(methods, |_| false);
        let openai = select_headless_auth_method(methods, |key| key == "OPENAI_API_KEY");
        append_test_log(
            &log_path,
            format!(
                "methods={methods:#?}\ncursor_only={cursor_only:?}\nno_credentials={no_credentials:?}\nopenai={openai:?}"
            ),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert_eq!(
            cursor_only,
            None,
            "interactive Cursor login must not be auto-invoked; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(
            no_credentials,
            None,
            "API-key auth without its credential must not be invoked; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(
            openai,
            Some("openai-api-key"),
            "known headless auth with its credential must be selected; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn production_handshake_budget_covers_supported_real_agent_watchdog() {
        const SUPPORTED_REAL_AGENT_WATCHDOG: Duration = Duration::from_secs(120);
        const SCHEDULING_HEADROOM: Duration = Duration::from_secs(60);

        assert_eq!(
            ACP_HANDSHAKE_TIMEOUT,
            SUPPORTED_REAL_AGENT_WATCHDOG + SCHEDULING_HEADROOM,
            "the bounded ACP startup budget must cover the established real-agent watchdog plus load headroom"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn standalone_handshake_stages_time_out_without_hanging() {
        struct Case {
            name: &'static str,
            script: &'static str,
            env: Vec<(String, String)>,
            expected_request: &'static str,
            expected_error: &'static str,
            forbidden_request: Option<&'static str>,
        }

        let cases = vec![
            Case {
                name: "initialize",
                script: r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_HANDSHAKE_TEST_LOG"
  IFS= read -r ignored
done
"#,
                env: Vec::new(),
                expected_request: "initialize",
                expected_error: "ACP initialize timed out",
                forbidden_request: None,
            },
            Case {
                name: "authenticate",
                script: r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_HANDSHAKE_TEST_LOG"
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"openai-api-key","name":"OpenAI API key"}]}}'
      ;;
    *'"method":"authenticate"'*) IFS= read -r ignored ;;
  esac
done
"#,
                env: vec![("OPENAI_API_KEY".to_string(), "test-key".to_string())],
                expected_request: "authenticate",
                expected_error: "ACP authenticate method \"openai-api-key\" timed out",
                forbidden_request: Some("session/new"),
            },
            Case {
                name: "session-new-with-preprovisioned-cursor-login",
                script: r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_HANDSHAKE_TEST_LOG"
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"cursor_login","name":"Cursor Login"}]}}'
      ;;
    *'"method":"session/new"'*) IFS= read -r ignored ;;
    *'"method":"authenticate"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":"auth","error":{"code":-32600,"message":"unexpected interactive auth"}}'
      ;;
  esac
done
"#,
                env: vec![(
                    "CURSOR_AUTH_TOKEN".to_string(),
                    "preprovisioned".to_string(),
                )],
                expected_request: "session/new",
                expected_error: "ACP session/new timed out",
                forbidden_request: Some("authenticate"),
            },
        ];

        for case in cases {
            let log_path = unique_acp_test_log(&format!("acp-handshake-timeout-{}", case.name));
            let mut env = case.env;
            env.push((
                "ACP_HANDSHAKE_TEST_LOG".to_string(),
                log_path.display().to_string(),
            ));
            let config = AcpSessionConfig {
                agent_command: AcpLaunchCommand {
                    binary: PathBuf::from("sh"),
                    args: vec!["-c".to_string(), case.script.to_string()],
                },
                agent_env_vars: env,
                ..Default::default()
            };
            let mut session = AcpAgentSession::new(format!("timeout-{}", case.name), config)
                .expect("create timeout test session");
            let started = Instant::now();
            let error = session
                .start_with_handshake_timeout(Duration::from_secs(1))
                .await
                .expect_err("unresponsive handshake stage must time out");
            let elapsed = started.elapsed();
            append_test_log(&log_path, format!("error={error:#}\nelapsed={elapsed:?}"));
            let log = std::fs::read_to_string(&log_path)
                .unwrap_or_else(|read_error| panic!("read {}: {read_error}", log_path.display()));
            let log_size = log.len();

            assert!(
                elapsed < Duration::from_secs(3),
                "{} handshake exceeded bounded test window ({elapsed:?}); full log: {} ({} bytes)",
                case.name,
                log_path.display(),
                log_size
            );
            assert!(
                error.to_string().contains(case.expected_error),
                "{} returned unexpected error {error:#}; full log: {} ({} bytes)",
                case.name,
                log_path.display(),
                log_size
            );
            assert!(
                log.contains(case.expected_request),
                "{} request was not executed; full log: {} ({} bytes)",
                case.expected_request,
                log_path.display(),
                log_size
            );
            if let Some(forbidden) = case.forbidden_request {
                assert!(
                    !log.contains(forbidden),
                    "{forbidden} must not run in the {} case; full log: {} ({} bytes)",
                    case.name,
                    log_path.display(),
                    log_size
                );
            }
            assert_eq!(session.state(), SessionState::Failed);
            assert!(session.is_ended());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn headless_authentication_error_fails_before_session_creation() {
        let log_path = unique_acp_test_log("acp-headless-auth-fail-fast");
        let script = r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_HANDSHAKE_TEST_LOG"
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"openai-api-key","name":"OpenAI API key"}]}}'
      ;;
    *'"method":"authenticate"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":"auth","error":{"code":-32000,"message":"Authentication required","data":"invalid API key"}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"must-not-run"}}'
      ;;
  esac
done
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: PathBuf::from("sh"),
                args: vec!["-c".to_string(), script.to_string()],
            },
            agent_env_vars: vec![
                ("OPENAI_API_KEY".to_string(), "invalid-test-key".to_string()),
                (
                    "ACP_HANDSHAKE_TEST_LOG".to_string(),
                    log_path.display().to_string(),
                ),
            ],
            ..Default::default()
        };
        let mut session = AcpAgentSession::new("auth-fail-fast".to_string(), config)
            .expect("create auth fail-fast session");
        let error = session.start().await.expect_err("auth error must fail startup");
        append_test_log(&log_path, format!("error={error:#}"));
        let log = std::fs::read_to_string(&log_path)
            .unwrap_or_else(|read_error| panic!("read {}: {read_error}", log_path.display()));
        let log_size = log.len();

        assert!(
            error.to_string().contains(
                "ACP authenticate method \"openai-api-key\" failed: Authentication required"
            ),
            "unexpected auth error {error:#}; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(log.contains("authenticate"));
        assert!(
            !log.contains("session/new"),
            "session/new must not follow failed authentication; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(session.state(), SessionState::Failed);
        assert!(session.is_ended());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn interactive_auth_required_error_explains_headless_remediation() {
        let log_path = unique_acp_test_log("acp-interactive-auth-required-diagnostic");
        let script = r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_HANDSHAKE_TEST_LOG"
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"cursor_login","name":"Cursor Login"}]}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"Authentication required"}}'
      ;;
    *'"method":"authenticate"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":"auth","error":{"code":-32600,"message":"interactive auth must not run"}}'
      ;;
  esac
done
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: PathBuf::from("sh"),
                args: vec!["-c".to_string(), script.to_string()],
            },
            agent_env_vars: vec![(
                "ACP_HANDSHAKE_TEST_LOG".to_string(),
                log_path.display().to_string(),
            )],
            ..Default::default()
        };
        let mut session = AcpAgentSession::new("auth-required".to_string(), config)
            .expect("create auth-required session");
        let error = session.start().await.expect_err("auth_required must fail startup");
        append_test_log(&log_path, format!("error={error:#}"));
        let log = std::fs::read_to_string(&log_path)
            .unwrap_or_else(|read_error| panic!("read {}: {read_error}", log_path.display()));
        let log_size = log.len();

        assert!(
            error
                .to_string()
                .contains("agent advertised authentication methods [\"cursor_login\"]"),
            "diagnostic must identify the unsupported advertised method; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            error.to_string().contains("Pre-provision the agent's login state"),
            "diagnostic must explain the headless remediation; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(!log.contains("authenticate"));
        assert_eq!(session.state(), SessionState::Failed);
        assert!(session.is_ended());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn authentication_preserves_notifications_received_before_its_response() {
        let log_path = unique_acp_test_log("acp-auth-pending-notification");
        let script = r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_HANDSHAKE_TEST_LOG"
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"openai-api-key","name":"OpenAI API key"}]}}'
      ;;
    *'"method":"authenticate"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"pending-notification","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"notification-before-auth"}}}}'
      printf '%s\n' '{"jsonrpc":"2.0","id":"auth","result":{}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"pending-notification"}}'
      ;;
  esac
done
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: PathBuf::from("sh"),
                args: vec!["-c".to_string(), script.to_string()],
            },
            agent_env_vars: vec![
                ("OPENAI_API_KEY".to_string(), "test-key".to_string()),
                (
                    "ACP_HANDSHAKE_TEST_LOG".to_string(),
                    log_path.display().to_string(),
                ),
            ],
            ..Default::default()
        };
        let mut session = AcpAgentSession::new("pending-notification".to_string(), config)
            .expect("create pending-notification session");
        session.start().await.expect("startup should complete");
        let events = std::iter::from_fn(|| session.poll_event()).collect::<Vec<_>>();
        append_test_log(&log_path, format!("events={events:#?}"));
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            events.iter().any(|event| matches!(
                event,
                SessionEvent::RawAcpMessage { raw_json, .. }
                    if raw_json.contains("notification-before-auth")
            )),
            "notification received before authenticate response was lost; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(session.state(), SessionState::Active);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn run_until_ended_does_not_lose_fast_agent_notification() {
        let log_path = unique_acp_test_log("acp-fast-agent-end-notification");
        let script = r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_FAST_END_TEST_LOG"
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[]}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"fast-end"}}'
      ;;
    *'"method":"session/prompt"'*)
      # Model a distribution wrapper whose reparented payload keeps the ACP
      # stdout pipe open after the wrapper itself exits.
      sleep 30 &
      printf 'descendant_pid=%s\n' "$!" >> "$ACP_FAST_END_TEST_LOG"
      printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
      exit 0
      ;;
  esac
done
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: PathBuf::from("sh"),
                args: vec!["-c".to_string(), script.to_string()],
            },
            initial_prompt: Some("finish immediately".to_string()),
            agent_env_vars: vec![(
                "ACP_FAST_END_TEST_LOG".to_string(),
                log_path.display().to_string(),
            )],
            ..Default::default()
        };
        let mut session =
            AcpAgentSession::new("fast-end".to_string(), config).expect("create fast session");

        session.start().await.expect("fast session should start");
        let wait_result =
            tokio::time::timeout(std::time::Duration::from_secs(3), session.run_until_ended())
                .await;
        append_test_log(
            &log_path,
            format!("wait_result={wait_result:?}\nstate={:?}", session.state()),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            wait_result.is_ok(),
            "fast agent completion or descendant cleanup was lost; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        wait_result
            .expect("timeout checked above")
            .expect("session completion should succeed");
        assert_eq!(session.state(), SessionState::Completed);
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn auto_answered_permission_is_not_emitted_as_turn_complete() {
        let log_path = unique_acp_test_log("acp-auto-answered-permission-lifecycle");
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn permission response echo process");
        let stdin = child.stdin.take().expect("cat stdin");
        let stdout = child.stdout.take().expect("cat stdout");
        let agent_process = Arc::new(Mutex::new(Some(AgentProcessHandle::without_process_group(
            child,
            FramedWrite::new(stdin, LinesCodec::new()),
        ))));
        let mut response_reader = FramedRead::new(stdout, LinesCodec::new());

        let session_id = "permission-lifecycle";
        let entry = UnifiedSessionEntry::builder(session_id)
            .workspace_dir(None)
            .session_socket_dir(PathBuf::from("/tmp/ah-sessions"))
            .sandbox_config(None)
            .max_backlog(0)
            .max_events(0)
            .pty_cols(120)
            .pty_rows(40)
            .initial_state(SessionState::Active)
            .build();
        let event_buffer = Arc::new(Mutex::new(VecDeque::new()));
        let request = json!({
            "jsonrpc": "2.0",
            "id": 17,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {
                    "toolCallId": "gated-write",
                    "kind": "edit",
                    "status": "pending"
                },
                "options": [
                    {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"}
                ]
            }
        })
        .to_string();

        AcpAgentSession::process_agent_line_static(
            session_id,
            &request,
            &entry.state_handle(),
            &entry.rewriter(),
            &entry.executor(),
            &None,
            &event_buffer,
            &Arc::new(Mutex::new(Vec::new())),
            &Arc::new(Notify::new()),
            &Arc::new(Mutex::new(HashSet::new())),
            &Arc::new(Mutex::new(HashMap::new())),
            &Arc::new(Mutex::new(None)),
            &entry,
            &agent_process,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(None),
        )
        .await;

        let response = tokio::time::timeout(Duration::from_secs(2), response_reader.next())
            .await
            .expect("permission response timeout")
            .expect("permission response stream closed")
            .expect("read permission response");
        let events = event_buffer.lock().await.clone();
        append_test_log(
            &log_path,
            format!("request={request}\nresponse={response}\nevents={events:#?}"),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            response.contains("\"optionId\":\"allow-once\""),
            "permission request was not answered allow-once; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            !events.iter().any(|event| matches!(
                event,
                SessionEvent::Status {
                    status: ah_domain_types::TaskState::Paused,
                    ..
                }
            )),
            "auto-answered permission must not terminate the turn; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(*entry.state_handle().lock().await, SessionState::Active);
        if let Some(mut process) = agent_process.lock().await.take() {
            let _ = process.child.kill().await;
            let _ = process.child.wait().await;
        };
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unanswerable_permission_preserves_waiting_state_and_paused_event() {
        let log_path = unique_acp_test_log("acp-unanswerable-permission-lifecycle");
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn permission response echo process");
        let stdin = child.stdin.take().expect("cat stdin");
        let stdout = child.stdout.take().expect("cat stdout");
        let agent_process = Arc::new(Mutex::new(Some(AgentProcessHandle::without_process_group(
            child,
            FramedWrite::new(stdin, LinesCodec::new()),
        ))));
        let mut response_reader = FramedRead::new(stdout, LinesCodec::new());

        let session_id = "unanswerable-permission-lifecycle";
        let entry = UnifiedSessionEntry::builder(session_id)
            .workspace_dir(None)
            .session_socket_dir(PathBuf::from("/tmp/ah-sessions"))
            .sandbox_config(None)
            .max_backlog(0)
            .max_events(0)
            .pty_cols(120)
            .pty_rows(40)
            .initial_state(SessionState::Active)
            .build();
        let event_buffer = Arc::new(Mutex::new(VecDeque::new()));
        let request = json!({
            "jsonrpc": "2.0",
            "id": 23,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": "reject-only", "status": "pending"},
                "options": [
                    {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"}
                ]
            }
        })
        .to_string();

        AcpAgentSession::process_agent_line_static(
            session_id,
            &request,
            &entry.state_handle(),
            &entry.rewriter(),
            &entry.executor(),
            &None,
            &event_buffer,
            &Arc::new(Mutex::new(Vec::new())),
            &Arc::new(Notify::new()),
            &Arc::new(Mutex::new(HashSet::new())),
            &Arc::new(Mutex::new(HashMap::new())),
            &Arc::new(Mutex::new(None)),
            &entry,
            &agent_process,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(None),
        )
        .await;

        let response =
            tokio::time::timeout(Duration::from_millis(150), response_reader.next()).await;
        let events = event_buffer.lock().await.clone();
        append_test_log(
            &log_path,
            format!("request={request}\nresponse={response:?}\nevents={events:#?}"),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            response.is_err(),
            "reject-only permission must not receive a fabricated allow response; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                SessionEvent::Status {
                    status: ah_domain_types::TaskState::Paused,
                    ..
                }
            )),
            "unanswerable permission must remain visibly paused; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(
            *entry.state_handle().lock().await,
            SessionState::WaitingForInput
        );
        if let Some(mut process) = agent_process.lock().await.take() {
            let _ = process.child.kill().await;
            let _ = process.child.wait().await;
        };
    }

    /// RA-Qwen: a `session/request_permission` whose `toolCall.rawInput` carries
    /// a `questions` array (qwen-code's `ask_user_question` surfaced over ACP) is
    /// answered with the SUBMIT outcome (`proceed_once`) AND a top-level `answers`
    /// map keyed by question INDEX → the FIRST (recommended) option label — the
    /// exact shape qwen's ACP bridge feeds to `onConfirm(outcome, { answers })`.
    /// Verified first-hand against qwen-code 0.14.5 `--acp`.
    #[test]
    #[serial_test::parallel(env)]
    fn qwen_question_permission_answer_selects_first_option_with_answers_map() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s1",
                "options": [
                    {"optionId": "proceed_once", "name": "Submit", "kind": "allow_once"},
                    {"optionId": "cancel", "name": "Cancel", "kind": "reject_once"}
                ],
                "toolCall": {
                    "toolCallId": "record_location",
                    "status": "pending",
                    "title": "Ask user 1 question",
                    "kind": "think",
                    "rawInput": {
                        "questions": [{
                            "header": "Location",
                            "multiSelect": false,
                            "question": "Where should I record the release note?",
                            "options": [
                                {"label": "notes.md", "description": "Append to notes"},
                                {"label": "CHANGELOG.md", "description": "Append to changelog"}
                            ]
                        }]
                    }
                }
            }
        });
        let answer = AcpAgentSession::build_qwen_question_permission_answer(&req)
            .expect("questions-carrying permission must be answered");
        assert_eq!(answer["outcome"]["outcome"], json!("selected"));
        assert_eq!(answer["outcome"]["optionId"], json!("proceed_once"));
        // Keyed by question index (stringified) → chosen option LABEL.
        assert_eq!(answer["answers"]["0"], json!("notes.md"));
    }

    /// A plain tool-execution approval gate (no `questions` in `rawInput`) is NOT
    /// treated as a qwen question: the helper returns `None` so the caller falls
    /// through to the normal allow-option path (regression guard).
    #[test]
    #[serial_test::parallel(env)]
    fn qwen_question_permission_answer_ignores_plain_approval_gate() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s1",
                "options": [
                    {"optionId": "proceed_once", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "cancel", "name": "Reject", "kind": "reject_once"}
                ],
                "toolCall": {
                    "toolCallId": "aqa-followup",
                    "status": "pending",
                    "title": "echo hi >> notes.md",
                    "kind": "execute",
                    "rawInput": {"command": "echo hi >> notes.md", "description": "record"}
                }
            }
        });
        assert!(
            AcpAgentSession::build_qwen_question_permission_answer(&req).is_none(),
            "a plain approval gate must not be answered as a qwen question"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn claude_remote_bash_hook_rewrites_bash_command_to_passthrough() {
        // The hook is a Node script run through `#!/usr/bin/env node`, as
        // Claude Code runs it; the dev shell puts `node` on PATH.
        which::which("node").unwrap_or_else(|error| {
            panic!(
                "this test needs `node` on PATH (the hook runs under `#!/usr/bin/env node`; \
                 the dev shell provides it): {error}"
            )
        });
        let temp = tempfile::TempDir::new().expect("temp dir");
        let hook = write_claude_remote_bash_hook(temp.path(), "session-c").expect("write hook");
        let hook_input = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {
                "command": "printf marker > m12_marker.txt",
                "description": "create marker"
            },
            "tool_use_id": "tool-1",
            "session_id": "session-c",
            "transcript_path": temp.path().join("transcript.jsonl"),
            "cwd": temp.path()
        })
        .to_string();

        // The hook was just written by the code under test, so a child another
        // test thread forked meanwhile may briefly hold it open (ETXTBSY).
        let mut child = ah_test_process_tree::retry_while_text_file_busy(|| {
            StdCommand::new(&hook)
                .env("AH_CMDTRACE_AH_PATH", "/opt/ah bin/ah")
                .env("AH_CMDTRACE_SESSION_SOCKET", "/tmp/session sock")
                .env("AH_CMDTRACE_REAL_SHELL", "/bin/sh")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
        })
        .expect("spawn hook");
        {
            use std::io::Write as _;
            child
                .stdin
                .as_mut()
                .expect("hook stdin")
                .write_all(hook_input.as_bytes())
                .expect("write hook input");
        }
        let output = child.reliable_wait_with_output().expect("hook output");
        assert!(
            output.status.success(),
            "hook should exit successfully ({:?}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).expect("hook JSON");
        let updated = value
            .pointer("/hookSpecificOutput/updatedInput/command")
            .and_then(Value::as_str)
            .expect("updated command");
        assert!(
            updated.contains("'/opt/ah bin/ah'"),
            "updated command should quote ah path, got: {updated}"
        );
        assert!(
            updated.contains("agent record --headless --passthrough --session-socket"),
            "updated command should route through passthrough recorder, got: {updated}"
        );
        assert!(
            updated.contains("printf marker > m12_marker.txt"),
            "updated command should preserve the original command, got: {updated}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn start_fails_when_session_new_returns_error() {
        let log_path = unique_acp_test_log("acp-session-new-error-notifies");
        let script = r#"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$ACP_HANDSHAKE_TEST_LOG"
  case "$line" in
    *'"id":1'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
      ;;
    *'"id":2'*)
      sleep 0.2
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"Invalid params","data":"Invalid UUID format for _meta.sessionId"}}'
      exit 0
      ;;
  esac
done
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: PathBuf::from("sh"),
                args: vec!["-c".to_string(), script.to_string()],
            },
            agent_env_vars: vec![(
                "ACP_HANDSHAKE_TEST_LOG".to_string(),
                log_path.display().to_string(),
            )],
            ..Default::default()
        };

        let mut session = AcpAgentSession::new("not-a-uuid".to_string(), config).expect("session");
        let failure_notify = session.event_notify.clone();
        let start_task = tokio::spawn(async move {
            let error = session.start().await.expect_err("session/new error should fail start");
            (session, error)
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if std::fs::read_to_string(&log_path).unwrap_or_default().contains("session/new") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("session/new request was not observed");
        tokio::time::timeout(Duration::from_secs(2), failure_notify.notified())
            .await
            .expect("session/new failure did not wake event waiters");
        let (session, err) = start_task.await.expect("join ACP startup task");
        let message = err.to_string();
        append_test_log(&log_path, format!("error={err:#}"));
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            message.contains("ACP session/new failed: Invalid params"),
            "unexpected error: {message}; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(session.state(), SessionState::Failed);
        assert!(session.is_ended());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn acp_text_file_write_creates_nested_workspace_parents() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let workspace_dir = Some(temp_dir.path().to_path_buf());
        let full_path = write_acp_text_file(
            &workspace_dir,
            ".ah/loop-state/agent-outputs/m0_supervisor_decision.json",
            r#"{"decision":"MILESTONE_COMPLETE"}"#,
        )
        .expect("write nested output file");

        assert_eq!(
            full_path,
            temp_dir.path().join(".ah/loop-state/agent-outputs/m0_supervisor_decision.json")
        );
        assert_eq!(
            std::fs::read_to_string(full_path).expect("read nested output file"),
            r#"{"decision":"MILESTONE_COMPLETE"}"#
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn acp_text_file_write_preserves_absolute_paths() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let absolute_path = temp_dir.path().join("nested/absolute-output.json");
        let full_path = write_acp_text_file(
            &Some(PathBuf::from("/workspace/ignored")),
            absolute_path.to_str().expect("utf-8 path"),
            "absolute",
        )
        .expect("write absolute output file");

        assert_eq!(full_path, absolute_path);
        assert_eq!(
            std::fs::read_to_string(full_path).expect("read absolute output file"),
            "absolute"
        );
    }

    /// Verifies session creation initializes with correct ID and state.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_session_creation() {
        let config = AcpSessionConfig::default();
        let session = AcpAgentSession::new("test-session".to_string(), config);
        assert!(session.is_ok());

        let session = session.unwrap();
        assert_eq!(session.session_id(), "test-session");
        assert_eq!(session.state(), SessionState::Created);
        assert!(!session.is_ended());
    }

    /// Proves the command-redirect precedence on `AcpAgentSession`:
    /// session-held `CommandRedirect::Remote` wins; when `Local`, the
    /// `AH_REMOTE_COMMAND_EXEC_SOCKET` env var is the fallback; when neither is
    /// set, `None`.
    ///
    /// NOTE: this test mutates a process-global env var, so it is deliberately
    /// self-contained and restores the prior value on exit. The env var name is
    /// specific enough that no other test in this crate touches it concurrently.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn command_redirect_precedence_over_env_fallback() {
        const ENV: &str = "AH_REMOTE_COMMAND_EXEC_SOCKET";
        let prior = std::env::var_os(ENV);
        // Start from a clean slate: neither redirect nor env set.
        unsafe {
            std::env::remove_var(ENV);
        }

        let config = AcpSessionConfig::default();
        let session =
            AcpAgentSession::new("redirect-session".to_string(), config).expect("create session");

        // 1. Redirect Local + env unset => None (today's plain-local behavior).
        assert_eq!(
            session.remote_command_exec_socket(),
            None,
            "no redirect and no env should resolve to None"
        );

        // 2. Redirect Local + env set => env value (the legacy fallback).
        let env_socket = PathBuf::from("/tmp/env-command-exec.sock");
        unsafe {
            std::env::set_var(ENV, &env_socket);
        }
        assert_eq!(
            session.remote_command_exec_socket(),
            Some(env_socket.clone()),
            "with Local redirect the env var must be the fallback"
        );

        // 3. Redirect Remote => redirect wins even though the env is still set.
        let redirect_socket = PathBuf::from("/tmp/redirect-command-exec.sock");
        session.set_command_redirect(CommandRedirect::Remote {
            command_exec_socket: redirect_socket.clone(),
            exec_nonce: Some("nonce-123".to_string()),
        });
        assert_eq!(
            session.remote_command_exec_socket(),
            Some(redirect_socket),
            "an explicit Remote redirect must take precedence over the env var"
        );

        // 4. Back to Local => env fallback again (redirect is not sticky).
        session.set_command_redirect(CommandRedirect::Local);
        assert_eq!(
            session.remote_command_exec_socket(),
            Some(env_socket),
            "resetting the redirect to Local restores the env fallback"
        );

        // Restore the prior env state.
        unsafe {
            match prior {
                Some(v) => std::env::set_var(ENV, v),
                None => std::env::remove_var(ENV),
            }
        }
    }

    /// Verifies emitted events are buffered in the session.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_event_buffering() {
        let config = AcpSessionConfig::default();
        let session = AcpAgentSession::new("test-session".to_string(), config).unwrap();

        // Emit an event
        session
            .emit_event(SessionEvent::Log {
                level: ah_domain_types::LogLevel::Info,
                message: "test message".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            })
            .await;

        // Check that event is buffered
        let buffer_len = session.event_buffer.lock().await.len();
        assert_eq!(buffer_len, 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prompt_stop_reason_tool_use_maps_to_running() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "result": { "stopReason": "tool_use" }
        });

        assert_eq!(
            task_state_from_prompt_response(&response),
            ah_domain_types::TaskState::Running
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prompt_stop_reason_cancelled_maps_to_cancelled() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "result": { "stopReason": "cancelled" }
        });

        assert_eq!(
            task_state_from_prompt_response(&response),
            ah_domain_types::TaskState::Cancelled
        );
    }

    /// Regression: `end_turn` must map to `Paused` (idle-repromptable), NOT `Completed`.
    /// `Completed` is a sticky final state in the TUI that blocks subsequent `Running`
    /// transitions on reprompt. `Paused` correctly represents "agent finished its turn
    /// but the session is still alive and can accept new prompts".
    #[test]
    #[serial_test::parallel(env)]
    fn prompt_stop_reason_end_turn_maps_to_paused_not_completed() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "result": { "stopReason": "end_turn" }
        });

        assert_eq!(
            task_state_from_prompt_response(&response),
            ah_domain_types::TaskState::Paused,
            "end_turn must map to Paused for reprompt flow, not Completed"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn failed_one_turn_process_termination_does_not_mask_exit_status() {
        let log_path = unique_acp_test_log("acp-failed-one-turn-termination");
        let terminated = AtomicBool::new(false);
        let result = record_turn_end_termination(
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected process-group termination failure",
            )),
            &terminated,
        );
        append_test_log(
            &log_path,
            format!(
                "result={result:?}\nturn_end_terminated={}",
                terminated.load(Ordering::Acquire)
            ),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            result.is_err(),
            "injected teardown failure was hidden; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            !terminated.load(Ordering::Acquire),
            "failed teardown would mask a later nonzero exit; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn running_output_processor_observes_late_lifecycle_policy_update() {
        let log_path = unique_acp_test_log("acp-late-lifecycle-policy-update");
        let mut session = AcpAgentSession::new(
            "late-lifecycle-policy".to_string(),
            AcpSessionConfig::default(),
        )
        .expect("create ACP session");
        let output_processor_policy = Arc::clone(&session.terminate_after_turn);
        session.set_terminate_after_turn(true);
        let after_enable = output_processor_policy.load(Ordering::Acquire);
        session.set_terminate_after_turn(false);
        let after_disable = output_processor_policy.load(Ordering::Acquire);
        append_test_log(
            &log_path,
            format!("after_enable={after_enable}\nafter_disable={after_disable}"),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            after_enable,
            "running output processor missed one-shot policy; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert!(
            !after_disable,
            "running output processor missed repromptable policy; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
    }

    /// Regression: an ACP `end_turn` response ends only the current turn. The
    /// same process transport must remain available for a subsequent structured
    /// prompt until the owning client explicitly stops the session.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn end_turn_keeps_live_agent_transport_available_for_follow_up() {
        let log_path = unique_acp_test_log("acp-end-turn-follow-up-transport");
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn follow-up echo process");
        let stdin = child.stdin.take().expect("cat stdin");
        let stdout = child.stdout.take().expect("cat stdout");
        let agent_process = Arc::new(Mutex::new(Some(AgentProcessHandle::without_process_group(
            child,
            FramedWrite::new(stdin, LinesCodec::new()),
        ))));
        let mut response_reader = FramedRead::new(stdout, LinesCodec::new());
        let session_id = "end-turn-follow-up";
        let entry = UnifiedSessionEntry::builder(session_id)
            .workspace_dir(None)
            .session_socket_dir(PathBuf::from("/tmp/ah-sessions"))
            .sandbox_config(None)
            .max_backlog(0)
            .max_events(0)
            .pty_cols(120)
            .pty_rows(40)
            .initial_state(SessionState::Active)
            .build();
        let state = entry.state_handle();
        let event_buffer = Arc::new(Mutex::new(VecDeque::new()));
        let pending = Arc::new(Mutex::new(HashSet::from(["3".to_string()])));
        let response = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": {"stopReason": "end_turn"}
        })
        .to_string();

        AcpAgentSession::process_agent_line_static(
            session_id,
            &response,
            &state,
            &entry.rewriter(),
            &entry.executor(),
            &None,
            &event_buffer,
            &Arc::new(Mutex::new(Vec::new())),
            &Arc::new(Notify::new()),
            &pending,
            &Arc::new(Mutex::new(HashMap::new())),
            &Arc::new(Mutex::new(None)),
            &entry,
            &agent_process,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(None),
        )
        .await;

        // Let the post-EndTurn launcher check run before proving that the
        // still-live process can carry another frame.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let process_status = {
            let mut process_guard = agent_process.lock().await;
            let process = process_guard.as_mut().expect("agent process retained");
            let status = process.child.try_wait().expect("inspect echo process");
            process
                .stdin_writer
                .send("follow-up-frame".to_string())
                .await
                .expect("write follow-up frame");
            status
        };
        let echoed = tokio::time::timeout(Duration::from_secs(2), response_reader.next())
            .await
            .expect("follow-up echo timeout")
            .expect("follow-up echo stream closed")
            .expect("read follow-up echo");
        let events = event_buffer.lock().await.clone();
        append_test_log(
            &log_path,
            format!(
                "process_status={process_status:?}\nechoed={echoed}\nstate={:?}\nevents={events:#?}",
                *state.lock().await
            ),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            process_status.is_none(),
            "EndTurn terminated the live agent process; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(
            echoed,
            "follow-up-frame",
            "EndTurn made the process transport unusable; full log: {} ({} bytes)",
            log_path.display(),
            log_size
        );
        assert_eq!(*state.lock().await, SessionState::WaitingForInput);

        if let Some(mut process) = agent_process.lock().await.take() {
            let _ = process.child.kill().await;
            let _ = process.child.wait().await;
        };
    }

    /// Same regression test for max_tokens — also idle-repromptable.
    #[test]
    #[serial_test::parallel(env)]
    fn prompt_stop_reason_max_tokens_maps_to_paused() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "result": { "stopReason": "max_tokens" }
        });

        assert_eq!(
            task_state_from_prompt_response(&response),
            ah_domain_types::TaskState::Paused,
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prompt_response_without_stop_reason_defaults_to_paused() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "result": { "meta": { "provider": "example" } }
        });

        assert_eq!(
            task_state_from_prompt_response(&response),
            ah_domain_types::TaskState::Paused
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prompt_response_with_null_error_defaults_to_paused() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "error": null,
            "result": { "meta": { "provider": "example" } }
        });

        assert_eq!(
            task_state_from_prompt_response(&response),
            ah_domain_types::TaskState::Paused
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pending_prompt_response_status_is_consumed_once() {
        let pending = Arc::new(Mutex::new(HashSet::new()));
        pending.lock().await.insert("42".to_string());

        let response = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "result": { "stopReason": "end_turn" }
        });

        let first = take_pending_prompt_response_status(&response, &pending).await;
        let second = take_pending_prompt_response_status(&response, &pending).await;

        assert_eq!(first, Some(ah_domain_types::TaskState::Paused));
        assert_eq!(second, None);
    }

    /// A deterministic ACP peer replaces only the paid provider; real process
    /// pipes, initialization, model response correlation and event routing run.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn acp_model_handshake_and_failed_turn_preserve_provider_error() {
        let log = unique_acp_test_log("acp-model-handshake-provider-error");
        let script = r#"
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get('method')
    reply = {'jsonrpc': '2.0', 'id': request.get('id')}
    if method == 'initialize':
        reply['result'] = {'protocolVersion': 1, 'agentCapabilities': {}, 'authMethods': []}
    elif method == 'session/new':
        reply['result'] = {'sessionId': 'provider-session', 'configOptions': [{'id': 'model', 'category': 'model', 'currentValue': 'native-choice'}]}
    elif method == 'session/set_config_option' and request['params']['configId'] == 'model' and request['params']['value'] == 'configured-quality':
        reply['result'] = {}
    else:
        reply['error'] = {'code': -32000, 'message': '404 not_found_error', 'data': {'model': 'not available'}}
    print(json.dumps(reply), flush=True)
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: "python3".into(),
                args: vec!["-u".into(), "-c".into(), script.into()],
            },
            ..Default::default()
        };
        let mut session = AcpAgentSession::new("model-handshake".into(), config).unwrap();
        session.start().await.unwrap();
        assert_eq!(session.selected_model(), Some("native-choice"));
        session.set_model("configured-quality").await.unwrap();
        assert_eq!(session.selected_model(), Some("configured-quality"));
        assert!(session.event_buffer.lock().await.iter().any(|event| matches!(
            event,
            SessionEvent::Orchestration { kind: ah_domain_types::OrchestrationKind::ModelSelected, payload: Some(payload), .. }
                if payload["model"] == "configured-quality"
        )), "acknowledged model must reach the recorder channel; log={}", log.display());
        let error = session
            .set_model("unavailable-model")
            .await
            .expect_err("must await the provider rejection");
        append_test_log(&log, format!("model error={error:#}"));
        assert!(
            format!("{error:#}").contains("404 not_found_error"),
            "log={}",
            log.display()
        );
        session.send_prompt("fail this turn").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if session.state() == SessionState::Failed {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("failed turn must reach Failed, not WaitingForInput");
        let events = session.event_buffer.lock().await.clone();
        append_test_log(&log, format!("events={events:#?}"));
        assert!(events.iter().any(|event| matches!(event, SessionEvent::Log { level: ah_domain_types::LogLevel::Error, message, .. }
            if message.contains("404 not_found_error") && message.contains("not available"))), "log={}", log.display());
        let failed = tokio::time::timeout(Duration::from_secs(2), session.run_until_ended())
            .await
            .expect("failed turn must not wait for process exit")
            .unwrap_err();
        assert!(format!("{failed:#}").contains("404 not_found_error"));
        session.stop().await.unwrap();
    }

    /// The deterministic peer models a bridge without optional model methods;
    /// real process pipes and the startup request/response handshake run. A
    /// requested model that cannot be selected must fail visibly, never be
    /// replaced silently by the agent's own choice.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unsupported_model_selection_fails_visibly() {
        let log = unique_acp_test_log("unsupported-model-selection");
        let script = r#"
import json, sys
for line in sys.stdin:
    r = json.loads(line)
    reply = {'jsonrpc': '2.0', 'id': r.get('id')}
    if r.get('method') == 'initialize':
        reply['result'] = {'protocolVersion': 1, 'agentCapabilities': {}, 'authMethods': []}
    elif r.get('method') == 'session/new':
        reply['result'] = {'sessionId': 'native-session', 'models': {'currentModelId': 'native-choice'}}
    else:
        reply['error'] = {'code': -32601, 'message': 'Method not found'}
    print(json.dumps(reply), flush=True)
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: "python3".into(),
                args: vec!["-u".into(), "-c".into(), script.into()],
            },
            ..Default::default()
        };
        let mut session = AcpAgentSession::new("unsupported-model".to_string(), config).unwrap();
        session.set_initial_model(Some("requested-choice".into()));
        let result = session.start().await;
        append_test_log(&log, format!("result={result:?}"));
        assert!(result.is_err(), "{}", log.display());
        session.stop().await.unwrap();

        // A model Agent Harbor pinned itself defers to the bridge's own choice.
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: "python3".into(),
                args: vec!["-u".into(), "-c".into(), script.into()],
            },
            ..Default::default()
        };
        let mut session = AcpAgentSession::new("unsupported-pinned".to_string(), config).unwrap();
        session.set_initial_model(Some("pinned-choice".into()));
        session.set_initial_model_is_pinned(true);
        let result = session.start().await;
        append_test_log(&log, format!("pinned result={result:?}"));
        assert!(result.is_ok(), "{}", log.display());
        assert_eq!(session.selected_model(), Some("native-choice"));
        session.stop().await.unwrap();
    }

    /// The peer replaces the paid provider only; real ACP pipes and lifecycle run.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn retryable_turn_error_allows_a_successful_reprompt() {
        let log = unique_acp_test_log("retryable-turn-reprompt");
        let script = r#"
import json, sys
turn = 0
for line in sys.stdin:
    r = json.loads(line)
    method = r.get('method')
    reply = {'jsonrpc': '2.0', 'id': r.get('id')}
    if method == 'initialize':
        reply['result'] = {'protocolVersion': 1, 'agentCapabilities': {}, 'authMethods': []}
    elif method == 'session/new':
        reply['result'] = {'sessionId': 'retry-session'}
        print('bridge diagnostic', flush=True)
    elif method == 'session/prompt':
        turn += 1
        if turn == 1:
            reply['error'] = {'code': -32603, 'message': 'Rate limited', 'data': {'errorKind': 'rate_limit'}}
        else:
            reply['result'] = {'stopReason': 'end_turn'}
    else:
        reply['result'] = {}
    print(json.dumps(reply), flush=True)
"#;
        let config = AcpSessionConfig {
            agent_command: AcpLaunchCommand {
                binary: "python3".into(),
                args: vec!["-u".into(), "-c".into(), script.into()],
            },
            event_cache_size: 32,
            backlog_size: 32,
            ..Default::default()
        };
        let mut session = AcpAgentSession::new("retry-turn".into(), config).unwrap();
        session.start().await.unwrap();
        session.send_prompt("first").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if session.pending_prompt_request_ids.lock().await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        append_test_log(&log, format!("state={:?}", session.state()));
        assert_eq!(
            session.state(),
            SessionState::WaitingForInput,
            "{}",
            log.display()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), session.run_until_ended())
                .await
                .is_err()
        );
        session.send_prompt("retry").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if session.pending_prompt_request_ids.lock().await.is_empty()
                    && session.state() == SessionState::WaitingForInput
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(session.turn_failure.lock().await.is_none());
        assert!(
            !session.entry.get_events().await.iter().any(|event| matches!(
                event,
                SessionEvent::Status {
                    status: ah_domain_types::TaskState::Failed,
                    ..
                }
            ))
        );
        assert!(session.get_backlog().await.iter().any(|line| line == "bridge diagnostic"));
        assert!(
            session.event_buffer.lock().await.iter().any(|event| matches!(event,
            SessionEvent::Log { message, .. } if message.contains("bridge diagnostic")))
        );
        session.stop().await.unwrap();
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn shared_prompt_registers_request_session_mapping() {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn sleep");
        let stdin = child.stdin.take().expect("stdin");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let shared_process = Arc::new(SharedAgentProcess::new(child, stdin_writer, "test".into()));

        let (_tx, rx) = tokio::sync::mpsc::channel(8);
        let config = AcpSessionConfig::default();
        let mut session = AcpAgentSession::new_with_shared_process(
            "session-mapped".to_string(),
            config,
            shared_process.clone(),
            rx,
        )
        .expect("session");

        session.send_prompt("hello").await.expect("send prompt");

        let mapped = shared_process.take_request_session("session-mapped:prompt:3").await;
        assert_eq!(mapped.as_deref(), Some("session-mapped"));

        let child_handle = shared_process.child_handle().clone();
        let mut child_guard = child_handle.lock().await;
        if let Some(mut child) = child_guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    /// A session that holds permission requests parks the agent's
    /// `session/request_permission` as an `agent_question` a person answers
    /// (its request `<session>:permission:<id>`, its options the gate's with
    /// their permission kinds) and keeps the request for the answer
    /// (`specs/REST-Service/API.md` § Answer a held question, the proposed
    /// amendment of 2026-12-01). Control: a session that does not hold them
    /// emits no question, as before.
    ///
    /// @tag ah-agents acp
    /// @spec specs/REST-Service/API.md#answer-a-held-question
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_held_permission_request_becomes_a_question() {
        async fn feed(entry: &UnifiedSessionEntry, session_id: &str) -> Vec<SessionEvent> {
            let event_buffer = Arc::new(Mutex::new(VecDeque::new()));
            let request = json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {"title": "Edit scratch.txt"},
                    "options": [
                        {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}
                    ]
                }
            })
            .to_string();
            AcpAgentSession::process_agent_line_static(
                session_id,
                &request,
                &entry.state_handle(),
                &entry.rewriter(),
                &entry.executor(),
                &None,
                &event_buffer,
                &Arc::new(Mutex::new(Vec::new())),
                &Arc::new(Notify::new()),
                &Arc::new(Mutex::new(HashSet::new())),
                &Arc::new(Mutex::new(HashMap::new())),
                &Arc::new(Mutex::new(None)),
                entry,
                &Arc::new(Mutex::new(None)),
                &Arc::new(AtomicBool::new(false)),
                &Arc::new(AtomicBool::new(false)),
                &Arc::new(None),
            )
            .await;
            let events: Vec<SessionEvent> = event_buffer.lock().await.iter().cloned().collect();
            events
        }
        let entry_for = |session_id: &str| {
            UnifiedSessionEntry::builder(session_id)
                .workspace_dir(None)
                .session_socket_dir(PathBuf::from("/tmp/ah-sessions"))
                .sandbox_config(None)
                .max_backlog(0)
                .max_events(0)
                .pty_cols(120)
                .pty_rows(40)
                .initial_state(SessionState::Active)
                .build()
        };

        let holding = entry_for("session-held");
        holding.held_permissions().set_holding(true);
        let events = feed(&holding, "session-held").await;
        let question = events
            .iter()
            .find_map(|event| match event {
                SessionEvent::AgentQuestion {
                    request,
                    prompt,
                    options,
                    ..
                } => Some((request.clone(), prompt.clone(), options.clone())),
                _ => None,
            })
            .expect("the held gate is a question");
        assert_eq!(question.0, "session-held:permission:7");
        assert_eq!(question.1, "Edit scratch.txt");
        let labels: Vec<(String, Option<ah_domain_types::PermissionOptionKind>)> = question
            .2
            .iter()
            .map(|option| (option.label.clone(), option.permission))
            .collect();
        assert_eq!(
            labels,
            vec![
                (
                    "Allow once".to_string(),
                    Some(ah_domain_types::PermissionOptionKind::AllowOnce)
                ),
                (
                    "Reject".to_string(),
                    Some(ah_domain_types::PermissionOptionKind::RejectOnce)
                ),
            ]
        );
        let held = holding.held_permissions().take_oldest().expect("the request is held");
        assert_eq!(held.key, "session-held:permission:7");

        let approving = entry_for("session-approves");
        let events = feed(&approving, "session-approves").await;
        assert!(
            !events.iter().any(|event| matches!(event, SessionEvent::AgentQuestion { .. })),
            "control: a session that does not hold permission requests asks no question"
        );
        assert!(approving.held_permissions().take_oldest().is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prompt_response_without_stop_reason_emits_completed_status_event() {
        let session_id = "session-events";
        let entry = UnifiedSessionEntry::builder(session_id)
            .workspace_dir(None)
            .session_socket_dir(PathBuf::from("/tmp/ah-sessions"))
            .sandbox_config(None)
            .max_backlog(0)
            .max_events(0)
            .pty_cols(120)
            .pty_rows(40)
            .initial_state(SessionState::Active)
            .build();

        let state = entry.state_handle();
        let message_rewriter = entry.rewriter();
        let terminal_executor = entry.executor();
        let workspace_dir = None;
        let event_buffer = Arc::new(Mutex::new(VecDeque::new()));
        let sinks: SinkList = Arc::new(Mutex::new(Vec::new()));
        let event_notify = Arc::new(Notify::new());
        let pending_prompt_request_ids = Arc::new(Mutex::new(HashSet::from([
            "session-events:prompt:3".to_string(),
        ])));
        let agent_process: Arc<Mutex<Option<AgentProcessHandle>>> = Arc::new(Mutex::new(None));

        let prompt_response = json!({
            "jsonrpc": "2.0",
            "id": "session-events:prompt:3",
            "result": {
                "content": [
                    {
                        "type": "text",
                        "text": "answer"
                    }
                ]
            }
        })
        .to_string();

        AcpAgentSession::process_agent_line_static(
            session_id,
            &prompt_response,
            &state,
            &message_rewriter,
            &terminal_executor,
            &workspace_dir,
            &event_buffer,
            &sinks,
            &event_notify,
            &pending_prompt_request_ids,
            &Arc::new(Mutex::new(HashMap::new())),
            &Arc::new(Mutex::new(None)),
            &entry,
            &agent_process,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(None),
        )
        .await;

        let events = event_buffer.lock().await.clone();
        assert!(
            events.iter().any(|event| {
                matches!(
                    event,
                    SessionEvent::Status {
                        status: ah_domain_types::TaskState::Paused,
                        ..
                    }
                )
            }),
            "expected prompt response to emit paused (idle-repromptable) status event"
        );
        assert_eq!(*state.lock().await, SessionState::WaitingForInput);
    }

    /// Regression test for Bug #2 (missing idle transition): when the prompt
    /// response's `result` contains content blocks with their own `stopReason`
    /// (e.g. `"tool_use"`) but no top-level `stopReason`, the system must still
    /// emit `Paused` — not `Running` from the nested value.
    ///
    /// The previous recursive `find_stop_reason` implementation would find
    /// `stopReason: "tool_use"` inside the content block and map it to
    /// `Running`, preventing the card from transitioning to idle.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prompt_response_with_nested_tool_use_stop_reason_still_emits_completed() {
        let session_id = "session-nested-sr";
        let entry = UnifiedSessionEntry::builder(session_id)
            .workspace_dir(None)
            .session_socket_dir(PathBuf::from("/tmp/ah-sessions"))
            .sandbox_config(None)
            .max_backlog(0)
            .max_events(0)
            .pty_cols(120)
            .pty_rows(40)
            .initial_state(SessionState::Active)
            .build();

        let state = entry.state_handle();
        let message_rewriter = entry.rewriter();
        let terminal_executor = entry.executor();
        let workspace_dir = None;
        let event_buffer = Arc::new(Mutex::new(VecDeque::new()));
        let sinks: SinkList = Arc::new(Mutex::new(Vec::new()));
        let event_notify = Arc::new(Notify::new());
        let pending_prompt_request_ids =
            Arc::new(Mutex::new(HashSet::from(
                ["nested-sr:prompt:3".to_string()],
            )));
        let agent_process: Arc<Mutex<Option<AgentProcessHandle>>> = Arc::new(Mutex::new(None));

        // A prompt response whose content block carries "stopReason": "tool_use"
        // but no top-level result.stopReason. The previous recursive scanner
        // would return "tool_use" and map it to Running.
        let prompt_response = json!({
            "jsonrpc": "2.0",
            "id": "nested-sr:prompt:3",
            "result": {
                "content": [
                    {
                        "type": "text",
                        "text": "Here is the result."
                    },
                    {
                        "type": "tool_use",
                        "name": "bash",
                        "stopReason": "tool_use",
                        "input": {"cmd": "echo done"}
                    }
                ]
            }
        })
        .to_string();

        AcpAgentSession::process_agent_line_static(
            session_id,
            &prompt_response,
            &state,
            &message_rewriter,
            &terminal_executor,
            &workspace_dir,
            &event_buffer,
            &sinks,
            &event_notify,
            &pending_prompt_request_ids,
            &Arc::new(Mutex::new(HashMap::new())),
            &Arc::new(Mutex::new(None)),
            &entry,
            &agent_process,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(None),
        )
        .await;

        let events = event_buffer.lock().await.clone();
        assert!(
            events.iter().any(|event| {
                matches!(
                    event,
                    SessionEvent::Status {
                        status: ah_domain_types::TaskState::Paused,
                        ..
                    }
                )
            }),
            "prompt response with nested tool_use stopReason must still emit \
             Paused (not Running). Events: {events:?}"
        );
        // Must NOT contain a Running status from the nested stopReason.
        assert!(
            !events.iter().any(|event| {
                matches!(
                    event,
                    SessionEvent::Status {
                        status: ah_domain_types::TaskState::Running,
                        ..
                    }
                )
            }),
            "must not emit Running status from nested content stopReason. Events: {events:?}"
        );
    }

    // ----------------------------------------------------------------------
    // ACP terminal/fs request-handler dispatch tests (Gaps A/B/C).
    //
    // These drive `process_agent_line_static` with a real `AgentProcessHandle`
    // backed by a `cat` child: any JSON-RPC reply the dispatcher writes to the
    // agent's stdin is echoed straight back on the child's stdout, where the
    // test reads and asserts on it. This lets us prove — deterministically,
    // with no real agent — that each handler REPLIES (so a delegating agent
    // never hangs) and that the reply matches the ACP schema wire shape.
    //
    // @tag ah-agents ssh-remote-sessions m12 acp terminal
    // @spec specs/SSH-Remote-Sessions.md
    // ----------------------------------------------------------------------

    use tokio::io::AsyncReadExt;

    /// Spawn a `cat` child and wrap it in an `AgentProcessHandle`. Replies the
    /// dispatcher writes to the child's stdin are echoed back on its stdout,
    /// which we return a reader for.
    async fn spawn_echo_agent_process() -> (
        Arc<Mutex<Option<AgentProcessHandle>>>,
        tokio::process::ChildStdout,
    ) {
        let mut child = Command::new("cat")
            .env_remove("AH_CMDTRACE_LOG")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("DYLD_INSERT_LIBRARIES")
            .env_remove("LD_PRELOAD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn cat echo agent");
        let stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");
        let stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
        let handle = AgentProcessHandle::without_process_group(child, stdin_writer);
        (Arc::new(Mutex::new(Some(handle))), stdout)
    }

    /// Read whatever bytes the echo agent produced within a short window and
    /// parse the first JSON-RPC message line. Returns `None` on timeout (i.e.
    /// no reply was produced — which is what we assert for notifications).
    async fn read_reply_json(stdout: &mut tokio::process::ChildStdout) -> Option<Value> {
        let mut buf = vec![0u8; 8192];
        let read =
            tokio::time::timeout(std::time::Duration::from_millis(500), stdout.read(&mut buf))
                .await;
        match read {
            Ok(Ok(n)) if n > 0 => {
                let text = String::from_utf8_lossy(&buf[..n]);
                text.lines().find_map(|line| {
                    let value: Value = serde_json::from_str(line).ok()?;
                    (value.get("jsonrpc").and_then(Value::as_str) == Some("2.0")).then_some(value)
                })
            }
            _ => None,
        }
    }

    /// Build the full argument set `process_agent_line_static` needs, sharing a
    /// real per-test `TerminalCommandExecutor` (via the session entry) so
    /// terminal handlers act on genuine state.
    fn dispatch_test_entry(session_id: &str) -> UnifiedSessionEntry {
        UnifiedSessionEntry::builder(session_id)
            .workspace_dir(None)
            .session_socket_dir(dispatch_test_socket_dir(session_id))
            .sandbox_config(None)
            .max_backlog(0)
            .max_events(0)
            .pty_cols(120)
            .pty_rows(40)
            .initial_state(SessionState::Active)
            .build()
    }

    fn dispatch_test_socket_dir(session_id: &str) -> PathBuf {
        #[cfg(unix)]
        let dir = PathBuf::from(format!("/tmp/ah-acp-{}-{session_id}", std::process::id()));

        #[cfg(not(unix))]
        let dir = std::env::temp_dir().join(format!("ah-acp-{}-{session_id}", std::process::id()));

        std::fs::create_dir_all(&dir).expect("create ACP dispatch test socket dir");
        dir
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn dispatch_test_socket_dir_fits_unix_socket_path_budget() {
        use std::os::unix::ffi::OsStrExt;

        let dir = dispatch_test_socket_dir("budget");
        let sample_socket = dir.join(format!("{}.sock", "0".repeat(36)));

        assert!(
            sample_socket.as_os_str().as_bytes().len() < 100,
            "ACP dispatch tests must not depend on long TMPDIR-backed Unix socket paths: {}",
            sample_socket.display()
        );
    }

    #[allow(clippy::too_many_arguments)]
    async fn drive_line(
        session_id: &str,
        line: &str,
        entry: &UnifiedSessionEntry,
        terminal_executor: &Arc<Mutex<TerminalCommandExecutor>>,
        agent_process: &Arc<Mutex<Option<AgentProcessHandle>>>,
    ) {
        let state = entry.state_handle();
        let message_rewriter = entry.rewriter();
        let workspace_dir = None;
        let event_buffer = Arc::new(Mutex::new(VecDeque::new()));
        let sinks: SinkList = Arc::new(Mutex::new(Vec::new()));
        let event_notify = Arc::new(Notify::new());
        let pending = Arc::new(Mutex::new(HashSet::new()));
        AcpAgentSession::process_agent_line_static(
            session_id,
            line,
            &state,
            &message_rewriter,
            terminal_executor,
            &workspace_dir,
            &event_buffer,
            &sinks,
            &event_notify,
            &pending,
            &Arc::new(Mutex::new(HashMap::new())),
            &Arc::new(Mutex::new(None)),
            entry,
            agent_process,
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(AtomicBool::new(false)),
            &Arc::new(None),
        )
        .await;
    }

    /// terminal/release replies with an empty-object result `{}` (ACP
    /// `ReleaseTerminalResponse`) and frees the terminal from the executor.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn terminal_release_replies_empty_and_frees_state() {
        let session_id = "disp-release";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        // Create a real terminal so release has something to free.
        let (term_id, _sock) = executor
            .lock()
            .await
            .create_terminal("sleep", &["2".to_string()], None, &[])
            .await
            .expect("create terminal");
        assert_eq!(executor.lock().await.active_count().await, 1);

        let line = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "terminal/release",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &line, &entry, &executor, &agent_process).await;

        let reply = read_reply_json(&mut stdout).await.expect("release reply");
        assert_eq!(reply["id"], json!(7));
        assert_eq!(
            reply["result"],
            json!({}),
            "release result must be empty object"
        );
        assert_eq!(
            executor.lock().await.active_count().await,
            0,
            "release must free the terminal"
        );
    }

    /// terminal/release answers `{}` (ACP `ReleaseTerminalResponse`) only once
    /// the terminal's real command has physically retired: its process is gone
    /// and its listening socket is closed, and the terminal is freed from the
    /// executor. An Agent that receives `{}` treats the command as dead, so an
    /// early success would lie to it. The protocol peer is an actual `cat`
    /// process (not a vendor agent) and is torn down explicitly at the end.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_terminal_release_replies_empty_only_after_physical_retirement() {
        let session_id = "disp-release-retirement";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        let mut workload =
            crate::terminal_executor::retirement_test_support::TerminalWorkload::start(
                &mut *executor.lock().await,
                "acp-release-retirement",
            )
            .await;
        let term_id = workload.handle.execution_id.clone();
        assert_eq!(executor.lock().await.active_count().await, 1);

        let line = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "terminal/release",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &line, &entry, &executor, &agent_process).await;
        // The dispatcher has already handed its reply to the peer's stdin, so
        // probe the command now, before the echo round-trip, and probe the
        // cheap listener before the slow (~100 ms) process-table scan: a reply
        // sent ahead of a concurrent retirement is still visible here, whereas
        // after reading the echo it would already have finished retiring.
        let listening_at_reply = workload.listener_exists();
        let alive_at_reply = workload.process_exists();
        let reply = read_reply_json(&mut stdout).await;
        workload.record(&format!(
            "ACP reply={reply:?}; alive={alive_at_reply}; listening={listening_at_reply}"
        ));
        workload.cleanup().await;
        let peer = agent_process.lock().await.take();
        if let Some(mut peer) = peer {
            peer.kill_tree().await.expect("retire the cat protocol peer");
        }
        let reply = reply.expect("release reply");
        assert!(
            !alive_at_reply && !listening_at_reply,
            "ACP success preceded physical command retirement \
             (alive={alive_at_reply}, listening={listening_at_reply}, reply={reply})"
        );
        assert_eq!(reply["id"], json!(7));
        assert_eq!(
            reply["result"],
            json!({}),
            "release result must be empty object"
        );
        assert_eq!(
            executor.lock().await.active_count().await,
            0,
            "release must free the terminal"
        );
    }

    /// The ACP success for terminal/release is CAUSED by confirmed retirement,
    /// not merely observed near it. The real worker's retirement confirmation
    /// is withheld and the release deadline bounded, so `release` itself must
    /// fail: an error reply with the terminal still registered is the only
    /// correct answer, whereas a handler that acknowledges `{}` before (or
    /// without) awaiting a successful release has already sent it. This
    /// depends on no timing window. Confirmation is then allowed, and the SAME
    /// terminal must be released through ACP with `{}`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_terminal_release_does_not_reply_success_when_retirement_is_unconfirmed() {
        let session_id = "disp-release-unconfirmed";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        let mut workload =
            crate::terminal_executor::retirement_test_support::TerminalWorkload::start(
                &mut *executor.lock().await,
                "acp-release-unconfirmed",
            )
            .await;
        let term_id = workload.handle.execution_id.clone();
        let gate = workload.withhold_retirement_confirmation();
        executor
            .lock()
            .await
            .set_release_timeout_for_test(Some(Duration::from_millis(100)));

        let release = |id: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "terminal/release",
                "params": { "sessionId": session_id, "terminalId": term_id }
            })
            .to_string()
        };
        drive_line(session_id, &release(8), &entry, &executor, &agent_process).await;
        let unconfirmed_reply = read_reply_json(&mut stdout).await;
        let registered_after_error = executor.lock().await.get_terminal(&term_id).await.is_some();

        // Allow confirmation, restore the production deadline, and retry the
        // same terminal through the same dispatcher.
        drop(gate);
        executor.lock().await.set_release_timeout_for_test(None);
        drive_line(session_id, &release(9), &entry, &executor, &agent_process).await;
        let confirmed_reply = read_reply_json(&mut stdout).await;
        let remaining = executor.lock().await.active_count().await;
        workload.record(&format!(
            "unconfirmed reply={unconfirmed_reply:?} registered={registered_after_error}; \
             confirmed reply={confirmed_reply:?} remaining={remaining}"
        ));
        workload.cleanup().await;
        let peer = agent_process.lock().await.take();
        if let Some(mut peer) = peer {
            peer.kill_tree().await.expect("retire the cat protocol peer");
        }

        let reply = unconfirmed_reply.expect("unconfirmed release reply");
        assert_eq!(reply["id"], json!(8));
        assert!(
            reply.get("result").is_none(),
            "ACP release acknowledged success although retirement was unconfirmed: {reply}"
        );
        assert_eq!(reply["error"]["code"], json!(-32000), "{reply}");
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("ownership retained"),
            "error must report retained ownership: {reply}"
        );
        assert!(
            registered_after_error,
            "an unconfirmed release must keep the terminal registered"
        );

        let reply = confirmed_reply.expect("confirmed release reply");
        assert_eq!(reply["id"], json!(9));
        assert_eq!(reply["result"], json!({}), "{reply}");
        assert_eq!(remaining, 0, "confirmed release must free the terminal");
    }

    /// terminal/kill replies with `{}` and kills-but-keeps: the terminal stays
    /// in the executor so a later wait/output can still read its exit status.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn terminal_kill_replies_empty_and_keeps_terminal() {
        let log_path = unique_acp_test_log("terminal-kill-completion");
        let _log_guard = AcpRegressionLog::new(log_path.clone());
        append_test_log(&log_path, "phase=setup");
        let session_id = "disp-kill";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        let (term_id, _sock) = executor
            .lock()
            .await
            .create_terminal("sleep", &["30".to_string()], None, &[])
            .await
            .expect("create terminal");

        let started = std::time::Instant::now();
        let line = json!({
            "jsonrpc": "2.0",
            "id": "k1",
            "method": "terminal/kill",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &line, &entry, &executor, &agent_process).await;

        let reply = read_reply_json(&mut stdout).await.expect("kill reply");
        append_test_log(
            &log_path,
            format!("kill_elapsed={:?} reply={reply}", started.elapsed()),
        );
        assert_eq!(reply["id"], json!("k1"));
        assert_eq!(
            reply["result"],
            json!({}),
            "kill result must be empty object; log={}",
            log_path.display()
        );
        assert_eq!(
            executor.lock().await.active_count().await,
            1,
            "kill must NOT release the terminal; log={}",
            log_path.display()
        );
        assert!(
            !executor.lock().await.is_running(&term_id).await,
            "a successful kill reply must happen after completion is published; log={}",
            log_path.display()
        );
        assert!(
            executor.lock().await.get_exit_status(&term_id).await.is_some(),
            "a successful kill reply must make final status observable; log={}",
            log_path.display()
        );

        let output_line = json!({
            "jsonrpc": "2.0",
            "id": "out-after-kill",
            "method": "terminal/output",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &output_line, &entry, &executor, &agent_process).await;
        let output_reply = read_reply_json(&mut stdout).await.expect("output-after-kill reply");
        append_test_log(&log_path, format!("output_reply={output_reply}"));
        assert_eq!(output_reply["id"], json!("out-after-kill"));
        assert_eq!(output_reply["result"]["isComplete"], json!(true));
        assert!(
            output_reply["result"]["exitStatus"].is_object(),
            "terminal/output must retain killed status; log={}",
            log_path.display()
        );

        let wait_line = json!({
            "jsonrpc": "2.0",
            "id": "wait-after-kill",
            "method": "terminal/wait_for_exit",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &wait_line, &entry, &executor, &agent_process).await;
        let wait_reply = read_reply_json(&mut stdout).await.expect("wait-after-kill reply");
        append_test_log(&log_path, format!("wait_reply={wait_reply}"));
        assert_eq!(wait_reply["id"], json!("wait-after-kill"));
        assert!(wait_reply["result"].get("exitCode").is_some());
        assert!(wait_reply["result"].get("signal").is_some());

        let repeated_line = json!({
            "jsonrpc": "2.0",
            "id": "k2",
            "method": "terminal/kill",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(
            session_id,
            &repeated_line,
            &entry,
            &executor,
            &agent_process,
        )
        .await;
        let repeated_reply = read_reply_json(&mut stdout).await.expect("repeated kill reply");
        append_test_log(&log_path, format!("repeated_reply={repeated_reply}"));
        assert_eq!(repeated_reply["result"], json!({}));
        assert_eq!(executor.lock().await.active_count().await, 1);

        let missing_line = json!({
            "jsonrpc": "2.0",
            "id": "missing-kill",
            "method": "terminal/kill",
            "params": { "sessionId": session_id, "terminalId": "not-registered" }
        })
        .to_string();
        drive_line(session_id, &missing_line, &entry, &executor, &agent_process).await;
        let missing_reply = read_reply_json(&mut stdout).await.expect("missing kill error reply");
        append_test_log(&log_path, format!("missing_reply={missing_reply}"));
        assert_eq!(missing_reply["error"]["code"], json!(-32000));
        assert_eq!(
            missing_reply["error"]["message"],
            json!("terminal/kill failed: Terminal not-registered does not exist"),
            "unknown terminal kill must return a precise protocol error; log={}",
            log_path.display(),
        );

        executor
            .lock()
            .await
            .release(&term_id)
            .await
            .expect("terminal cleanup must succeed");
    }

    /// terminal/wait_for_exit (correct snake_case) replies with a FLATTENED
    /// `{ exitCode, signal }` result (ACP `WaitForTerminalExitResponse` with
    /// `#[serde(flatten)]`) — NOT nested under `exitStatus`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn terminal_wait_for_exit_replies_flattened_exit_status() {
        let session_id = "disp-wait";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        // A command that exits quickly with code 0.
        let (term_id, _sock) = executor
            .lock()
            .await
            .create_terminal("true", &[], None, &[])
            .await
            .expect("create terminal");

        let line = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "terminal/wait_for_exit",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &line, &entry, &executor, &agent_process).await;

        // The handler spawns a task that replies once the terminal exits; give
        // it a slightly larger read window via retry.
        let mut reply = None;
        for _ in 0..20 {
            if let Some(r) = read_reply_json(&mut stdout).await {
                reply = Some(r);
                break;
            }
        }
        let reply = reply.expect("wait_for_exit reply");
        assert_eq!(reply["id"], json!(99));
        let result = &reply["result"];
        assert!(
            result.get("exitStatus").is_none(),
            "wait_for_exit result must be FLATTENED, not nested under exitStatus: {result}"
        );
        assert!(
            result.get("exitCode").is_some(),
            "wait_for_exit result must carry top-level exitCode: {result}"
        );
        assert!(
            result.get("signal").is_some(),
            "wait_for_exit result must carry a top-level signal field: {result}"
        );

        executor
            .lock()
            .await
            .release(&term_id)
            .await
            .expect("terminal cleanup must succeed");
    }

    /// An unknown REQUEST method (has an `id`) gets a JSON-RPC -32601
    /// method-not-found error so a delegating agent never hangs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn unknown_request_method_gets_method_not_found_error() {
        let session_id = "disp-unknown-req";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        let line = json!({
            "jsonrpc": "2.0",
            "id": 55,
            "method": "totally/unknown_method",
            "params": {}
        })
        .to_string();
        drive_line(session_id, &line, &entry, &executor, &agent_process).await;

        let reply = read_reply_json(&mut stdout).await.expect("error reply");
        assert_eq!(reply["id"], json!(55));
        assert_eq!(reply["error"]["code"], json!(-32601));
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("totally/unknown_method"),
            "error message must name the method: {reply}"
        );
    }

    /// An unknown NOTIFICATION (no `id`) must produce NO reply — the
    /// method-not-found fallback must never fire for notifications.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn unknown_notification_gets_no_reply() {
        let session_id = "disp-unknown-notif";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        let line = json!({
            "jsonrpc": "2.0",
            "method": "some/notification",
            "params": { "foo": "bar" }
        })
        .to_string();
        drive_line(session_id, &line, &entry, &executor, &agent_process).await;

        let reply = read_reply_json(&mut stdout).await;
        assert!(
            reply.is_none(),
            "an unknown notification (no id) must NOT be answered, got: {reply:?}"
        );
    }

    /// Higher-layer round-trip: an agent that issues the full delegating
    /// terminal sequence `terminal/create` -> `terminal/output` ->
    /// `terminal/wait_for_exit` -> `terminal/release` must get a reply to EACH
    /// request (no hang) and observe the correct exit status. This mirrors what
    /// a genuinely-delegating ACP agent (claude-agent-acp / goose) does after a
    /// tool call. Because `terminal/create` runs a real command in a real
    /// `TerminalCommandExecutor`, this proves the round-trip end-to-end at the
    /// ah-agents dispatch layer.
    ///
    /// @tag ah-agents ssh-remote-sessions m12 acp terminal
    /// @spec specs/SSH-Remote-Sessions.md
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::parallel(env)]
    async fn terminal_create_output_wait_release_round_trips_without_hanging() {
        let session_id = "disp-roundtrip";
        let entry = dispatch_test_entry(session_id);
        let executor = entry.executor();
        let (agent_process, mut stdout) = spawn_echo_agent_process().await;

        // 1) terminal/create — intercepted, runs the command, replies terminalId.
        let create = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "terminal/create",
            "params": {
                "sessionId": session_id,
                "command": "sh",
                "args": ["-c", "printf hello; sleep 0.4; exit 3"],
                "env": []
            }
        })
        .to_string();
        drive_line(session_id, &create, &entry, &executor, &agent_process).await;
        let create_reply = read_reply_json(&mut stdout).await.expect("create reply");
        assert_eq!(create_reply["id"], json!(1));
        let term_id = create_reply["result"]["terminalId"]
            .as_str()
            .unwrap_or_else(|| {
                panic!("terminal/create reply must include result.terminalId string, got: {create_reply}")
            })
            .to_string();

        // 2) terminal/output — must reply (output + optional exit status).
        let output = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "terminal/output",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &output, &entry, &executor, &agent_process).await;
        let output_reply = read_reply_json(&mut stdout).await.expect("output reply");
        assert_eq!(output_reply["id"], json!(2));
        assert!(output_reply["result"].get("output").is_some());

        // Wait until the command has finished and the completion monitor has
        // had time to emit its events. This proves completion does not make the
        // terminal id unusable before the agent explicitly releases it.
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;

        // 3) terminal/wait_for_exit — must reply with flattened exit status.
        let wait = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "terminal/wait_for_exit",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &wait, &entry, &executor, &agent_process).await;
        let mut wait_reply = None;
        for _ in 0..40 {
            if let Some(r) = read_reply_json(&mut stdout).await {
                wait_reply = Some(r);
                break;
            }
        }
        let wait_reply = wait_reply.expect("wait_for_exit reply (no hang)");
        assert_eq!(wait_reply["id"], json!(3));
        assert_eq!(
            wait_reply["result"]["exitCode"],
            json!(3),
            "exit code from `exit 3` must round-trip: {wait_reply}"
        );

        // 4) terminal/release — must reply {} and free the terminal.
        let release = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "terminal/release",
            "params": { "sessionId": session_id, "terminalId": term_id }
        })
        .to_string();
        drive_line(session_id, &release, &entry, &executor, &agent_process).await;
        let release_reply = read_reply_json(&mut stdout).await.expect("release reply");
        assert_eq!(release_reply["id"], json!(4));
        assert_eq!(release_reply["result"], json!({}));
        assert_eq!(executor.lock().await.active_count().await, 0);
    }
}
