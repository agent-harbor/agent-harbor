// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC7 in-VM `LocalServices` implementation.
//!
//! The in-VM `ah` daemon (`ah server enrollment-agent`, running inside
//! the executor VM) installs an [`InVmLocalServices`] so the pull-RPC
//! dispatcher can route requests sent from the host across the
//! enrollment QUIC channel.
//!
//! At SC7 the only RPC we actually wire is [`LocalServices::execute_agent`]:
//! it spawns the requested agent CLI (`codex`, `claude`, …), captures
//! the process's stdout/stderr, waits for it to exit, and returns the
//! captured payload to the host. The other RPCs (branch diff, file read,
//! …) keep their `not_implemented` default — they are unblocked when
//! the AgentFS branch service lands inside the VM.
//!
//! ## Why this lives in `ah-cli`
//!
//! The `LocalServices` trait is defined in
//! [`crate::server::pull_rpc_dispatcher`] (same crate). Pulling the
//! production impl into a separate crate would force a circular
//! workspace dependency (`ah-cli` -> X -> `ah-cli`'s in-VM seam), so
//! the impl sits next to the dispatcher.

use std::path::PathBuf;
use std::process::Stdio;

use async_trait::async_trait;
use tokio::process::Command;
use tracing::{debug, info, warn};

use ah_executor_control_proto::{
    AgentExitPayload, BranchFilePayload, BranchFileWrittenPayload, PullRpcError, SessionDiffPayload,
};

use crate::server::pull_rpc_dispatcher::{ExecuteAgentRequest, LocalServices};

/// Production `LocalServices` for the in-VM daemon.
///
/// Holds optional defaults so the host's `ExecuteAgentRequest` can omit
/// fields the operator pinned at daemon-startup time (e.g. a default
/// `cwd` baked into the VM recipe).
#[derive(Debug, Default, Clone)]
pub struct InVmLocalServices {
    /// Default working directory for spawned agents when the request
    /// omits `cwd`. `None` lets the agent process inherit the daemon's
    /// CWD.
    pub default_cwd: Option<PathBuf>,
}

impl InVmLocalServices {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_default_cwd(mut self, cwd: PathBuf) -> Self {
        self.default_cwd = Some(cwd);
        self
    }
}

/// Maximum number of bytes of stdout/stderr the dispatcher captures and
/// echoes back to the host. Large enough for a realistic codex response
/// (multi-page reply) but small enough to keep the JSON envelope under
/// the pull-RPC `MAX_MESSAGE_BYTES` cap with room for the surrounding
/// frame.
const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;

/// Resolve the on-PATH binary for `agent_kind` ("codex", "claude", …).
///
/// We use the raw kind string as the executable name; the SC5 VM image
/// already installs each agent under `/usr/local/bin/<kind>` and
/// PATH-prepends that directory. Falling through to the bare name lets
/// operators drop a wrapper script onto PATH without rebuilding the
/// image.
///
/// On the macOS LaunchDaemon path, the daemon inherits the system
/// default `PATH=/usr/bin:/bin:/usr/sbin:/sbin` from launchd —
/// `/usr/local/bin` is NOT included. We therefore probe the canonical
/// `/usr/local/bin/<kind>` path explicitly before falling back to a
/// bare name (which would rely on `Command::new` doing a `PATH` lookup
/// the daemon can't satisfy by default).
fn resolve_agent_binary(agent_kind: &str) -> String {
    // Defensive: strip any path components that may have slipped into
    // the request — we only execute the basename (or the canonical
    // installation path) to avoid spawning a path-traversed binary.
    let basename = std::path::Path::new(agent_kind)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| agent_kind.to_string());

    // Try the canonical install path first (works for the SC5 image
    // layout where every agent lives under /usr/local/bin/<kind>).
    // When the path resolves we return it; otherwise fall through to
    // the bare name so an operator who PATH-prepends a wrapper script
    // still wins.
    let canonical = format!("/usr/local/bin/{}", basename);
    if std::path::Path::new(&canonical).exists() {
        return canonical;
    }
    basename
}

/// Truncate `s` to the last `max_bytes` bytes on a UTF-8 char boundary.
/// Mirrors the "tail of the captured output" convention so the host
/// always sees the latest bytes (the most relevant on failure).
fn tail_bytes(bytes: Vec<u8>, max_bytes: usize) -> String {
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    let start = bytes.len() - max_bytes;
    // Walk forward to the next valid UTF-8 char boundary so the lossy
    // conversion doesn't replace partial-multibyte chars with U+FFFD.
    let mut cut = start;
    while cut < bytes.len() && (bytes[cut] & 0b1100_0000) == 0b1000_0000 {
        cut += 1;
    }
    let mut out = String::from("…[truncated]…\n");
    out.push_str(&String::from_utf8_lossy(&bytes[cut..]));
    out
}

#[async_trait]
impl LocalServices for InVmLocalServices {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        Err(PullRpcError::not_implemented(format!(
            "in-VM AgentFS branch service not wired yet (session_id={session_id})"
        )))
    }

    async fn read_branch_file(
        &self,
        branch_id: &str,
        path: &str,
    ) -> Result<BranchFilePayload, PullRpcError> {
        Err(PullRpcError::not_implemented(format!(
            "in-VM AgentFS branch service not wired yet (branch_id={branch_id}, path={path})"
        )))
    }

    async fn write_branch_file(
        &self,
        branch_id: &str,
        path: &str,
        _bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        Err(PullRpcError::not_implemented(format!(
            "in-VM AgentFS branch service not wired yet (branch_id={branch_id}, path={path})"
        )))
    }

    async fn execute_agent(
        &self,
        request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        let binary = resolve_agent_binary(request.agent);
        info!(
            component = "in-vm-local-services",
            agent = %binary,
            cwd = ?request.cwd,
            model = ?request.model,
            non_interactive = request.non_interactive,
            has_prompt = request.prompt.is_some(),
            "execute_agent: spawning agent"
        );

        let mut cmd = Command::new(&binary);

        // codex CLI: `codex exec [--model M] [PROMPT]` runs in headless
        // mode and writes the agent's reply to stdout. The host always
        // sets `non_interactive=true` for the `--sandbox vm` path, so
        // we always go through the `exec` subcommand for codex.
        //
        // For other agents we fall back to a `<binary> [--model M] [PROMPT]`
        // shape: it covers `claude` (which accepts a positional prompt in
        // non-interactive mode) and surfaces a useful error from any agent
        // that doesn't.
        if binary == "codex" {
            cmd.arg("exec");
            // `--full-auto` skips the interactive approval prompts the
            // exec subcommand would otherwise emit. Matches the
            // non-interactive shape used by `ah agent start --agent codex`.
            cmd.arg("--full-auto");
        }

        if let Some(model) = request.model {
            cmd.arg("--model").arg(model);
        }

        if let Some(cwd) = request.cwd {
            cmd.current_dir(cwd);
        } else if let Some(default_cwd) = &self.default_cwd {
            cmd.current_dir(default_cwd);
        }

        // Forward stdio configuration: we want to capture stdout/stderr
        // so we can pack them into the response; stdin is closed so the
        // agent can't block waiting for input (matches the non-interactive
        // contract of `--sandbox vm`).
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        // Pass the prompt last as a positional argument. This works for
        // codex's `exec` subcommand and most other CLI agents.
        if let Some(prompt) = request.prompt {
            // Defensive: if the prompt starts with a dash the CLI parser
            // might mistake it for a flag. The `--` sentinel keeps the
            // argv unambiguous.
            if prompt.starts_with('-') {
                cmd.arg("--");
            }
            cmd.arg(prompt);
        }

        debug!(
            component = "in-vm-local-services",
            agent = %binary,
            "spawning agent process"
        );

        let output = match cmd.output().await {
            Ok(o) => o,
            Err(err) => {
                warn!(
                    component = "in-vm-local-services",
                    agent = %binary,
                    error = %err,
                    "failed to spawn / wait on agent process"
                );
                return Err(PullRpcError::internal(format!(
                    "failed to spawn agent '{binary}': {err}"
                )));
            }
        };

        let exit_code = output.status.code().unwrap_or(-1);
        let stdout = tail_bytes(output.stdout, MAX_CAPTURE_BYTES);
        let stderr = tail_bytes(output.stderr, MAX_CAPTURE_BYTES);
        info!(
            component = "in-vm-local-services",
            agent = %binary,
            exit_code,
            stdout_bytes = stdout.len(),
            stderr_bytes = stderr.len(),
            "agent process exited"
        );

        Ok(AgentExitPayload {
            exit_code,
            stdout,
            stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn execute_agent_runs_trivial_command() {
        // Use `/bin/echo` as a stand-in agent so the test doesn't depend
        // on a real codex install. The dispatcher takes any binary on
        // PATH, so this exercises the same code path as a real codex
        // invocation.
        let svc = InVmLocalServices::new();
        let req = ExecuteAgentRequest {
            agent: "echo",
            prompt: Some("hello-from-test"),
            cwd: None,
            model: None,
            non_interactive: true,
            fs_snapshots: None,
        };
        let resp = svc.execute_agent(req).await.expect("execute_agent should succeed");
        assert_eq!(resp.exit_code, 0);
        assert!(
            resp.stdout.contains("hello-from-test"),
            "stdout = {:?}",
            resp.stdout
        );
    }

    #[tokio::test]
    async fn execute_agent_returns_internal_on_missing_binary() {
        let svc = InVmLocalServices::new();
        let req = ExecuteAgentRequest {
            agent: "this-binary-definitely-does-not-exist-on-path",
            prompt: None,
            cwd: None,
            model: None,
            non_interactive: true,
            fs_snapshots: None,
        };
        let err = svc.execute_agent(req).await.expect_err("should fail");
        assert_eq!(err.code, "internal");
    }

    #[tokio::test]
    async fn tail_bytes_truncates_on_overflow() {
        let big = vec![b'x'; MAX_CAPTURE_BYTES + 1024];
        let s = tail_bytes(big, MAX_CAPTURE_BYTES);
        assert!(s.starts_with("…[truncated]…"));
    }

    #[tokio::test]
    async fn tail_bytes_leaves_small_payload_unchanged() {
        let s = tail_bytes(b"short".to_vec(), MAX_CAPTURE_BYTES);
        assert_eq!(s, "short");
    }
}
