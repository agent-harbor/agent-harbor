// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent status-line`: the status-line command Agent Harbor launches
//! Claude Code (2.1.251 and later) with (`specs/Inbox-Prioritization.md`
//! § "Sources, in order of precedence", item 1).
//!
//! Claude Code runs the status line on every update with the session's state
//! as JSON on stdin (<https://code.claude.com/docs/en/statusline>). Since
//! 2.1.251 that JSON carries `prompt_cache`, the main conversation's cache:
//! `warm`, `ttl` (`"5m"` or `"1h"`), `expires_at` (Unix seconds) and
//! `recache_tokens_if_cold`. This command sends those fields to the recorder
//! that owns the session (its IPC socket, `AH_RECORDER_IPC_SOCKET`), which
//! records them as the session's `agent_cache_report` event; the server's
//! warmth estimate takes them over every other source.
//!
//! The same input names Claude Code's own session (`session_id`, which a
//! `--resume` keeps) and its running total (`cost.total_cost_usd`). Those go
//! to the recorder as the session's `agent_session_report` event: the
//! session viewer finds the earlier sessions of a resumed conversation by the
//! native id (the lineage total) and shows the total as the cost popup's
//! cross-check (`specs/LLM-Request-Capture.md` LRC-AREQ2).
//!
//! Then it prints the status line the user configured, if any: the launch
//! hands that command over in [`STATUS_LINE_CHAIN_ENV`], and it runs with the
//! same input, its output printed unchanged. Without one it prints nothing.
//!
//! A status line must never break the agent's screen: the command exits 0
//! whatever happens, forwards nothing from input it cannot read, and never
//! waits on the recorder longer than [`RECORDER_DEADLINE`].

use std::path::Path;
use std::time::Duration;

use ah_agents::claude::STATUS_LINE_CHAIN_ENV;
use ah_rest_api_contract::{SessionAgentCacheReportEvent, SessionAgentSessionReportEvent};
use clap::Args;

/// How long the command waits for the recorder's answer: the status line is
/// drawn after it returns.
pub const RECORDER_DEADLINE: Duration = Duration::from_secs(1);

/// The most status-line input read; Claude Code's is a few kilobytes.
const MAX_INPUT_BYTES: u64 = 1 << 20;

/// Arguments for `ah agent status-line` (none: everything arrives on stdin
/// and in the environment).
#[derive(Args, Clone, Debug, Default)]
pub struct AgentStatusLineArgs {}

impl AgentStatusLineArgs {
    /// Forward the report, print the user's status line, exit 0.
    pub async fn run(self) -> anyhow::Result<()> {
        let input = read_input();
        let socket = super::turn_boundary::recorder_socket(|name| std::env::var(name).ok());
        let chain = std::env::var(STATUS_LINE_CHAIN_ENV)
            .ok()
            .filter(|command| !command.trim().is_empty());
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        // Claude Code cancels a status line still running when the next update
        // comes. Ending on that signal drops the user's line, which kills it
        // and everything it started ([`ChainProcesses`]).
        let output = tokio::select! {
            output = status_line(&input, socket.as_deref(), chain.as_deref(), now_ms) => output,
            () = cancelled() => return Ok(()),
        };
        use std::io::Write as _;
        let mut stdout = std::io::stdout().lock();
        if let Err(error) = stdout.write_all(&output).and_then(|()| stdout.flush()) {
            tracing::debug!(
                component = "ah-cli",
                "could not print the status line: {error}"
            );
        }
        Ok(())
    }
}

/// Resolves when this command is told to stop (`SIGTERM`, `SIGHUP`,
/// `SIGINT`; Ctrl+C on Windows). Never, when no handler can be installed.
async fn cancelled() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hup), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
            signal(SignalKind::interrupt()),
        ) else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = hup.recv() => {}
            _ = int.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// The status-line input on stdin, at most [`MAX_INPUT_BYTES`]; empty from a
/// terminal or on a read error.
fn read_input() -> Vec<u8> {
    use std::io::{IsTerminal as _, Read as _};
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Vec::new();
    }
    let mut input = Vec::new();
    if let Err(error) = stdin.lock().take(MAX_INPUT_BYTES).read_to_end(&mut input) {
        tracing::debug!(
            component = "ah-cli",
            "could not read the status-line input: {error}"
        );
    }
    input
}

/// What the status line prints for `input`: forwards the cache report to
/// the recorder at `socket` (when both exist), then runs `chain` (the user's
/// status line) with the same input and returns its output.
pub async fn status_line(
    input: &[u8],
    socket: Option<&Path>,
    chain: Option<&str>,
    now_ms: u64,
) -> Vec<u8> {
    // Both at once: Claude Code cancels a status line still running when the
    // next update comes, so the user's line must not wait on the recorder.
    let report = async {
        match (cache_report(input, now_ms), socket) {
            (Some(report), Some(socket)) => forward(report, socket).await,
            (Some(_), None) => tracing::debug!(
                component = "ah-cli",
                "no recorder socket in the status line's environment; the cache report is not \
                 forwarded"
            ),
            (None, _) => {}
        }
        if let (Some(report), Some(socket)) = (session_report(input, now_ms), socket) {
            forward_session_report(report, socket).await;
        }
    };
    let line = async {
        match chain {
            // A user status line that is this command would run itself again
            // without end.
            Some(command) if command.contains("agent status-line") => {
                tracing::debug!(
                    component = "ah-cli",
                    "the chained status line is Agent Harbor's own; not running it"
                );
                Vec::new()
            }
            Some(command) => run_chain(command, input, CHAIN_DEADLINE).await,
            None => Vec::new(),
        }
    };
    tokio::join!(report, line).1
}

/// The cache report in Claude Code's status-line input, stamped `now_ms`:
/// `None` when the input is not JSON or carries no `prompt_cache` with a
/// boolean `warm` (Claude Code before 2.1.251, or before the main
/// conversation's first response).
pub fn cache_report(input: &[u8], now_ms: u64) -> Option<SessionAgentCacheReportEvent> {
    let value: serde_json::Value = serde_json::from_slice(input).ok()?;
    let cache = value.get("prompt_cache")?.as_object()?;
    Some(SessionAgentCacheReportEvent {
        warm: cache.get("warm")?.as_bool()?,
        ttl_secs: cache.get("ttl").and_then(serde_json::Value::as_str).and_then(ttl_secs),
        expires_at: cache.get("expires_at").and_then(serde_json::Value::as_u64),
        recache_tokens_if_cold: cache
            .get("recache_tokens_if_cold")
            .and_then(serde_json::Value::as_u64),
        timestamp: now_ms,
    })
}

/// The agent session report in Claude Code's status-line input, stamped
/// `now_ms`: its `session_id` and `cost.total_cost_usd`
/// (<https://code.claude.com/docs/en/statusline>; Claude Code 2.1.312's
/// status-line input builder writes `session_id` with the hook fields and
/// `cost: { total_cost_usd, … }` from the same counter as its `cost-state`
/// transcript entries). `None` when the input is not JSON or names no
/// session; a total that is missing, negative or not finite is left out.
pub fn session_report(input: &[u8], now_ms: u64) -> Option<SessionAgentSessionReportEvent> {
    let value: serde_json::Value = serde_json::from_slice(input).ok()?;
    let session_id = value
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let total = value
        .pointer("/cost/total_cost_usd")
        .and_then(serde_json::Value::as_f64)
        .filter(|usd| usd.is_finite() && *usd >= 0.0)
        .map(|usd| (usd * 1_000_000.0).round() as u64);
    Some(SessionAgentSessionReportEvent {
        agent: b"claude".to_vec(),
        native_session_id: session_id.as_bytes().to_vec(),
        total_cost_micro_usd: total,
        // The recorder knows whether its launch resumed; it sets this.
        resumed: false,
        timestamp: now_ms,
        source: ah_rest_api_contract::AGENT_SESSION_REPORT_SOURCE_STATUS_LINE
            .as_bytes()
            .to_vec(),
    })
}

/// Send `report` to the recorder, logging (never failing) what goes wrong.
async fn forward_session_report(report: SessionAgentSessionReportEvent, socket: &Path) {
    let client = ah_recorder::ipc::IpcClient::new(socket.to_path_buf());
    match tokio::time::timeout(
        RECORDER_DEADLINE,
        client.notify_agent_session_report(report),
    )
    .await
    {
        Ok(Ok(response)) if response.is_success() => {}
        Ok(Ok(response)) => tracing::debug!(
            component = "ah-cli",
            socket = %socket.display(),
            "the recorder refused the agent session report: {}",
            response.error_message().unwrap_or_default()
        ),
        Ok(Err(error)) => tracing::debug!(
            component = "ah-cli",
            socket = %socket.display(),
            "could not send the agent session report to the recorder: {error}"
        ),
        Err(_) => tracing::debug!(
            component = "ah-cli",
            socket = %socket.display(),
            "the recorder did not answer the agent session report in time"
        ),
    }
}

/// A lifetime as Claude Code spells it (`"5m"`, `"1h"`; seconds as `"30s"`)
/// in seconds.
fn ttl_secs(ttl: &str) -> Option<u64> {
    let ttl = ttl.trim();
    let unit = ttl.chars().last()?;
    let count: u64 = ttl[..ttl.len() - unit.len_utf8()].parse().ok()?;
    let scale = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return None,
    };
    count.checked_mul(scale)
}

/// Send `report` to the recorder, logging (never failing) what goes wrong.
async fn forward(report: SessionAgentCacheReportEvent, socket: &Path) {
    let client = ah_recorder::ipc::IpcClient::new(socket.to_path_buf());
    match tokio::time::timeout(RECORDER_DEADLINE, client.notify_cache_report(report)).await {
        Ok(Ok(response)) if response.is_success() => {}
        Ok(Ok(response)) => tracing::debug!(
            component = "ah-cli",
            socket = %socket.display(),
            "the recorder refused the cache report: {}",
            response.error_message().unwrap_or_default()
        ),
        Ok(Err(error)) => tracing::debug!(
            component = "ah-cli",
            socket = %socket.display(),
            "could not send the cache report to the recorder: {error}"
        ),
        Err(_) => tracing::debug!(
            component = "ah-cli",
            socket = %socket.display(),
            "the recorder did not answer the cache report in time"
        ),
    }
}

/// How long the user's status line may run. Claude Code shows nothing new
/// while a status line runs and cancels it at the next update, so one that
/// hangs is stopped rather than waited on.
pub const CHAIN_DEADLINE: Duration = Duration::from_secs(10);

/// The shell Claude Code runs a status line in
/// (<https://code.claude.com/docs/en/statusline#windows-configuration>):
/// `sh` on Unix; on Windows Git Bash when it is installed, else PowerShell.
fn status_line_shell(command: &str) -> tokio::process::Command {
    let (program, flag) = if !cfg!(windows) {
        ("sh", "-c")
    } else if which::which("bash").is_ok() {
        ("bash", "-c")
    } else {
        ("powershell", "-Command")
    };
    let mut shell = tokio::process::Command::new(program);
    if program == "powershell" {
        shell.arg("-NoProfile");
    }
    shell.arg(flag).arg(command);
    shell
}

/// The user's status line and everything it started, killed when dropped:
/// at its deadline, when Claude Code cancels this command, and after it
/// exits (whatever it left running). On Unix it runs in a process group of
/// its own, so killing the shell does not leave its children behind; on
/// Windows `kill_on_drop` stops the shell.
// Only the unix group kill reads the pid; elsewhere this is a bare drop guard.
#[cfg_attr(not(unix), allow(dead_code))]
struct ChainProcesses(Option<u32>);

impl Drop for ChainProcesses {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.0.and_then(|pid| libc::pid_t::try_from(pid).ok()) {
            // SAFETY: a signal to the group this command created for the
            // user's line; a group already gone is ESRCH, ignored.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
    }
}

/// Run the user's status-line `command` as Claude Code would, with `input`
/// on its stdin, and return what Claude Code would show: its stdout when it
/// exits 0, nothing when it fails, cannot run, or outlasts `deadline` (it is
/// then killed with everything it started).
async fn run_chain(command: &str, input: &[u8], deadline: Duration) -> Vec<u8> {
    use tokio::io::AsyncWriteExt as _;
    let mut shell = status_line_shell(command);
    shell
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(unix)]
    shell.process_group(0);
    let mut child = match shell.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(
                component = "ah-cli",
                "could not run the user's status line: {error}"
            );
            return Vec::new();
        }
    };
    let _processes = ChainProcesses(child.id());
    // Written while the output is read: a command that prints more than a
    // pipe holds before reading its input would otherwise never finish.
    let writer = child.stdin.take().map(|mut stdin| {
        let input = input.to_vec();
        tokio::spawn(async move {
            // A command that does not read its input closes the pipe early.
            let _ = stdin.write_all(&input).await;
        })
    });
    // Dropping the timed-out wait drops the child, which kills it.
    let outcome = tokio::time::timeout(deadline, child.wait_with_output()).await;
    if let Some(writer) = writer {
        writer.abort();
    }
    match outcome {
        Ok(Ok(output)) if output.status.success() => output.stdout,
        Ok(Ok(output)) => {
            tracing::debug!(
                component = "ah-cli",
                "the user's status line exited {}; nothing is shown",
                output.status
            );
            Vec::new()
        }
        Ok(Err(error)) => {
            tracing::debug!(
                component = "ah-cli",
                "the user's status line failed: {error}"
            );
            Vec::new()
        }
        Err(_) => {
            tracing::debug!(
                component = "ah-cli",
                "the user's status line ran past {deadline:?} and was stopped"
            );
            Vec::new()
        }
    }
}

#[cfg(test)]
#[path = "status_line_tests.rs"]
mod tests;
