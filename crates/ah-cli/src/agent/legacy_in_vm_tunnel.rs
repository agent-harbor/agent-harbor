// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **LEGACY (slated for deletion in LR4).**
//!
//! Host-daemon-driven Dev-VM session runner (M4-M6 of
//! `specs/Public/Dev-VM-Sessions.md`).
//!
//! This file was renamed from `in_vm_tunnel.rs` to `legacy_in_vm_tunnel.rs`
//! by Legacy-Retirement-Integration LR2 — the live `ah agent start
//! --sandbox vm` flow now uses
//! [`crate::agent::vm_provisioning::run_session_via_enrolled_vm`] (the
//! M9-M15 + BI1-BI5 wire path) by default. The legacy SSH-R + cred-mount
//! code path stays in the tree only behind the hidden
//! `--legacy-vm-transport` flag so the `ah agent start` UX has an escape
//! hatch while the new wire path beds in. LR4 deletes this file, the
//! `--dir`-based cred-mount machinery in `cred_mounts.rs`, and the
//! `ah-vm-cred-bootstrap` shell script.
//!
//! Original M4 description (kept for context until LR4 lands):
//!
//! Replaces the legacy "bootstrap `ah webui` inside the VM + POST a task
//! over its REST API" pipeline with the architecture described in
//! [Dev-VM-Sessions.md §Implementation changes (concrete diff vs. today)]
//! (../../../../specs/Public/Dev-VM-Sessions.md):
//!
//! 1. Ensure the per-user AH daemon is up on the host
//!    ([`ah_daemon::current_port`]).
//! 2. Open an SSH `-R` reverse tunnel forwarding the host's daemon REST
//!    port into the VM at `127.0.0.1:<daemon_port>`. The tunnel is owned
//!    by an RAII [`SshReverseTunnel`] handle and torn down on `Drop`.
//! 3. Exec `ah agent start [args]` directly over SSH with
//!    `AH_DAEMON_URL=http://127.0.0.1:<daemon_port>` injected into the
//!    remote environment. The agent's foreground stdio is inherited so
//!    the operator sees output as it streams.
//! 4. Wait for the agent to exit; drop the tunnel; report the exit
//!    status.
//!
//! The argv-construction helpers ([`build_ssh_reverse_tunnel_args`],
//! [`build_remote_agent_command`], [`build_ssh_agent_exec_argv`]) are
//! pure functions of `SshEndpoint` / `daemon_port` / `AgentStartArgs` so
//! they can be unit-tested without a real VM or SSH server. The two
//! process-spawning entry points ([`spawn_ssh_reverse_tunnel`] and
//! [`run_agent_over_ssh`]) layer `tokio::process::Command` on top of
//! them.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;

use ah_domain_types::AgentSoftware;
use ah_vm::orchestrator::SshEndpoint;
use anyhow::{Context, Result, anyhow};
use tokio::process::{Child, Command};

use super::cred_mounts::{BOOTSTRAP_SCRIPT_SOURCE, REMOTE_BOOTSTRAP_PATH};
use super::start::AgentStartArgs;

/// Default `ah` binary path inside the AH base image. Matches the
/// install location used by the layered-image pipeline (see
/// `ah-vm-image-templates/docs/layered-image-architecture.md`).
///
/// The remote invocation is `bash -lc '… ah agent start …'` so a login
/// shell's `$PATH` resolution will also find an `ah` on `/usr/local/bin`,
/// but we pass the full path explicitly to make the contract testable
/// and to avoid surprises if the user customises their VM's PATH.
const DEFAULT_REMOTE_AH_BIN: &str = "ah";

/// Build the argv for an `ssh -R …` reverse-tunnel invocation that maps
/// `127.0.0.1:<daemon_port>` inside the VM onto the host's loopback
/// `127.0.0.1:<daemon_port>`.
///
/// The returned vector is suitable for `Command::new("ssh").args(&argv)`.
/// It mirrors the conventions used elsewhere in the codebase
/// (`crates/ah-vm/src/bootstrap.rs::setup_ssh_tunnel` — the local-port
/// forward variant being removed by M4):
///
/// - `-N`: do not execute a remote command (tunnel-only).
/// - `-T`: disable pseudo-terminal allocation (this is a service connection).
/// - `-R <port>:127.0.0.1:<port>`: reverse-forward host loopback into VM.
/// - `-p <ssh_port>`: VM SSH port.
/// - `-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null`:
///   ephemeral VMs rotate host keys per boot; accept on first sight.
/// - `-o LogLevel=ERROR`: suppress noisy "Warning: Permanently added…".
/// - `-o ExitOnForwardFailure=yes`: fail fast if the forward cannot be
///   established (the agent invocation depends on the tunnel being up).
/// - `-o ServerAliveInterval=30`: keep the tunnel alive over idle phases.
/// - `-i <identity>`: VM identity key when supplied by the orchestrator.
///
/// Unlike the legacy bootstrap helper this function does NOT use `-f`
/// (background after auth). We keep the ssh process in the foreground so
/// the caller's [`SshReverseTunnel`] can manage its lifetime and tear it
/// down deterministically on `Drop`.
pub fn build_ssh_reverse_tunnel_args(ssh: &SshEndpoint, daemon_port: u16) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::with_capacity(20);
    argv.push("-N".into());
    argv.push("-T".into());
    argv.push("-R".into());
    argv.push(format!("{daemon_port}:127.0.0.1:{daemon_port}").into());
    argv.push("-p".into());
    argv.push(ssh.port.to_string().into());
    argv.push("-o".into());
    argv.push("StrictHostKeyChecking=no".into());
    argv.push("-o".into());
    argv.push("UserKnownHostsFile=/dev/null".into());
    argv.push("-o".into());
    argv.push("LogLevel=ERROR".into());
    argv.push("-o".into());
    argv.push("ExitOnForwardFailure=yes".into());
    argv.push("-o".into());
    argv.push("ServerAliveInterval=30".into());
    if let Some(ref identity) = ssh.identity_file {
        argv.push("-i".into());
        argv.push(identity.clone().into_os_string());
    }
    argv.push(format!("{}@{}", ssh.user, ssh.host).into());
    argv
}

/// Build the POSIX shell command that runs in the VM's login shell.
///
/// The returned string is intended to be passed as the single argument
/// to `bash -lc '<cmd>'` over the SSH connection produced by
/// [`build_ssh_agent_exec_argv`]. It performs three sequential steps:
///
/// 1. (M5) `chmod +x <REMOTE_BOOTSTRAP_PATH> && <REMOTE_BOOTSTRAP_PATH>`
///    — runs the per-session credential-mount bootstrap script that was
///    scp'd into the VM by [`upload_bootstrap_script`]. Symlinks
///    orchestrator-specific shared-folder mounts (e.g. Tart's
///    `/Volumes/My Shared Files/<name>`) into the standard ah-agents
///    source paths (`$HOME/.codex`, `$HOME/.claude`, …). The script is
///    idempotent and silently skips entries whose source mount is
///    missing.
/// 2. (M4) `export AH_DAEMON_URL=http://127.0.0.1:<port>` — so the VM
///    agent's recorders (PTY, LLM proxy, cmd-trace, session-file
///    watcher) stream AHR records back to the host daemon via the
///    tunnel — see [Auto-Daemonization.md §AHR streaming upstream]
///    (../../../../specs/Public/Auto-Daemonization.md).
/// 3. `exec ah agent start [args]` — the in-VM agent invocation.
///
/// Only a minimal set of forwardable agent-start flags is included
/// (`--agent`, `--prompt`, `--non-interactive`, `--model`). The full
/// flag-passthrough surface is M6+ territory; the legacy
/// [`crate::agent::start::DevcontainerTaskRequest`] used the same
/// minimal subset so we are not regressing functionality.
///
/// The remote `ah` binary path is `ah` (resolved via the login shell's
/// `$PATH`), matching the convention in the AH base image.
pub fn build_remote_agent_command(
    daemon_port: u16,
    args: &AgentStartArgs,
    agent_software: AgentSoftware,
) -> String {
    let mut out = String::new();

    // (1) Bootstrap step — M5 credential-mount normalisation. We run
    // this BEFORE setting AH_DAEMON_URL or invoking `ah` so any per-
    // operator credentials are visible by the time `ah agent start`
    // probes `$HOME/.codex/`, `$HOME/.claude/`, etc.
    out.push_str("chmod +x ");
    out.push_str(&shell_quote(REMOTE_BOOTSTRAP_PATH));
    out.push_str(" && ");
    out.push_str(&shell_quote(REMOTE_BOOTSTRAP_PATH));
    out.push_str(" && ");

    // (2) Daemon URL.
    out.push_str("export AH_DAEMON_URL=");
    out.push_str(&shell_quote(&format!("http://127.0.0.1:{daemon_port}")));
    out.push_str(" && exec ");
    out.push_str(DEFAULT_REMOTE_AH_BIN);
    out.push_str(" agent start");
    out.push_str(" --agent ");
    out.push_str(agent_software.cli_arg());
    if args.non_interactive {
        out.push_str(" --non-interactive");
    }
    if let Some(model) = args.model.as_ref().filter(|m| !m.is_empty()) {
        out.push_str(" --model ");
        out.push_str(&shell_quote(model));
    }
    if let Some(prompt) = args.prompt.as_ref().filter(|p| !p.is_empty()) {
        out.push_str(" --prompt ");
        out.push_str(&shell_quote(prompt));
    }
    // Forward the snapshot provider so the in-VM `ah agent start` does
    // not fall back to AgentFS (Linux/Windows-only) on macOS guests when
    // the host operator already picked `git`. Without this, the in-VM
    // invocation fails with "Provider 'agentfs' is only available on
    // Linux/Windows".
    out.push_str(" --fs-snapshots ");
    out.push_str(args.fs_snapshots.as_config_str());
    // Forward --cwd so callers can point the in-VM agent at a workspace
    // path that exists inside the guest (the host's CWD is typically
    // not valid inside the VM unless explicitly mounted).
    if let Some(cwd) = args.cwd.as_ref() {
        out.push_str(" --cwd ");
        out.push_str(&shell_quote(&cwd.to_string_lossy()));
    }
    out
}

/// Build the full argv for `ssh … bash -lc '<remote-cmd>'` that runs an
/// AH agent inside the VM with the host daemon's REST URL exported.
///
/// Returns the argv to be passed to `Command::new("ssh").args(...)`.
/// Pair this with [`build_remote_agent_command`] to construct the inner
/// shell command. Most callers should use [`build_ssh_agent_exec_argv`]
/// which does both at once.
pub fn build_ssh_agent_exec_options(ssh: &SshEndpoint) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::with_capacity(14);
    argv.push("-T".into());
    argv.push("-p".into());
    argv.push(ssh.port.to_string().into());
    argv.push("-o".into());
    argv.push("StrictHostKeyChecking=no".into());
    argv.push("-o".into());
    argv.push("UserKnownHostsFile=/dev/null".into());
    argv.push("-o".into());
    argv.push("LogLevel=ERROR".into());
    argv.push("-o".into());
    argv.push("ServerAliveInterval=30".into());
    if let Some(ref identity) = ssh.identity_file {
        argv.push("-i".into());
        argv.push(identity.clone().into_os_string());
    }
    argv.push(format!("{}@{}", ssh.user, ssh.host).into());
    argv
}

/// Convenience wrapper that returns the full `ssh` argv (including the
/// remote `bash -lc '<cmd>'` trailing arguments).
///
/// The second element of the returned tuple is the same remote-command
/// string that was appended to the argv, exposed separately for tests
/// that want to assert on its content without re-parsing the argv.
pub fn build_ssh_agent_exec_argv(
    ssh: &SshEndpoint,
    daemon_port: u16,
    args: &AgentStartArgs,
    agent_software: AgentSoftware,
) -> (Vec<OsString>, String) {
    let mut argv = build_ssh_agent_exec_options(ssh);
    let remote_cmd = build_remote_agent_command(daemon_port, args, agent_software);
    // `ssh` joins all trailing argv elements with spaces before sending
    // them to the remote shell, so `bash`, `-lc`, `<cmd>` would be
    // concatenated *unquoted* and the remote shell would parse it as
    // `bash -lc <first-word-of-cmd>` with subsequent tokens becoming
    // positional parameters. Wrap the whole thing in a single argv slot
    // with the script argument shell-quoted, so the remote shell sees
    // `bash -lc '<cmd>'` verbatim.
    let wrapped = format!("bash -lc {}", shell_quote(&remote_cmd));
    argv.push(wrapped.into());
    (argv, remote_cmd)
}

/// Build the `scp` argv that uploads `local_source` to `remote_path`
/// inside the VM identified by `ssh`.
///
/// Returns a vector suitable for `Command::new("scp").args(&argv)`. The
/// flag layout matches [`build_ssh_agent_exec_options`] (so the same
/// host-key / log-level / identity policy applies) plus the destination
/// pair `<local_source> <user>@<host>:<remote_path>` at the end.
///
/// `scp` uses `-P` (capital) for the SSH port; `ssh` uses `-p`. This is
/// the only divergence from the regular SSH argv shape, and we deal
/// with it here so the helper presents a uniform interface to callers.
pub fn build_scp_upload_args(
    ssh: &SshEndpoint,
    local_source: &Path,
    remote_path: &str,
) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::with_capacity(14);
    argv.push("-P".into());
    argv.push(ssh.port.to_string().into());
    argv.push("-o".into());
    argv.push("StrictHostKeyChecking=no".into());
    argv.push("-o".into());
    argv.push("UserKnownHostsFile=/dev/null".into());
    argv.push("-o".into());
    argv.push("LogLevel=ERROR".into());
    argv.push("-o".into());
    argv.push("ConnectTimeout=15".into());
    if let Some(ref identity) = ssh.identity_file {
        argv.push("-i".into());
        argv.push(identity.clone().into_os_string());
    }
    argv.push(local_source.as_os_str().to_owned());
    argv.push(format!("{}@{}:{}", ssh.user, ssh.host, remote_path).into());
    argv
}

/// Write `BOOTSTRAP_SCRIPT_SOURCE` to a temporary file on the host
/// and scp it into the VM at [`REMOTE_BOOTSTRAP_PATH`].
///
/// The function returns the [`tempfile::NamedTempFile`] so the caller
/// can keep it alive until scp finishes; on Drop the temp file is
/// removed. The in-VM file at `REMOTE_BOOTSTRAP_PATH` is left in place
/// for the agent invocation (and the future base-image install)
/// because the OS reaps `/tmp` on shutdown for ephemeral VMs.
///
/// Errors:
/// - I/O errors writing the temp file.
/// - `scp` failed to spawn or returned non-zero (logged with stderr).
pub async fn upload_bootstrap_script(ssh: &SshEndpoint) -> Result<tempfile::NamedTempFile> {
    let mut tmp = tempfile::Builder::new()
        .prefix("ah-vm-cred-bootstrap-")
        .suffix(".sh")
        .tempfile()
        .context("failed to create local tempfile for ah-vm-cred-bootstrap")?;
    // The embedded script source must be written as bytes (no LF
    // conversion) so the shell parses it identically to the in-repo
    // file. `std::io::Write::write_all` does no conversion on Unix or
    // Windows, which is the right behavior here.
    {
        use std::io::Write;
        tmp.as_file_mut()
            .write_all(BOOTSTRAP_SCRIPT_SOURCE.as_bytes())
            .context("failed to write embedded ah-vm-cred-bootstrap to tempfile")?;
        tmp.as_file_mut().flush().ok();
    }

    let argv = build_scp_upload_args(ssh, tmp.path(), REMOTE_BOOTSTRAP_PATH);

    tracing::info!(
        local = %tmp.path().display(),
        remote = %REMOTE_BOOTSTRAP_PATH,
        ssh_host = %ssh.host,
        "uploading ah-vm-cred-bootstrap to VM"
    );

    let output = Command::new("scp")
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| {
            format!(
                "failed to spawn scp for ah-vm-cred-bootstrap upload to {}@{}:{}",
                ssh.user, ssh.host, ssh.port
            )
        })?;

    if !output.status.success() {
        return Err(anyhow!(
            "scp upload of ah-vm-cred-bootstrap failed (exit {}): {}{}",
            output.status.code().map(|c| c.to_string()).unwrap_or_else(|| "<signal>".into()),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    Ok(tmp)
}

/// POSIX single-quote escape for a shell word.
///
/// `'foo'\''bar'` is the canonical pattern for embedding a literal
/// single quote inside a single-quoted string in POSIX shells.
fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// RAII handle for the `ssh -R` reverse tunnel started by
/// [`spawn_ssh_reverse_tunnel`]. The child process is killed when this
/// value is dropped so the host port is released even if the agent
/// invocation panics or returns an error.
pub struct SshReverseTunnel {
    child: Option<Child>,
    daemon_port: u16,
}

impl SshReverseTunnel {
    /// Daemon port this tunnel is forwarding into the VM.
    pub fn daemon_port(&self) -> u16 {
        self.daemon_port
    }

    /// Take ownership of the underlying child process (e.g. to await its
    /// exit explicitly). After this call `Drop` becomes a no-op.
    pub fn take_child(&mut self) -> Option<Child> {
        self.child.take()
    }
}

impl Drop for SshReverseTunnel {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // `start_kill` is non-blocking — fine for Drop. The OS reaps
            // the zombie when we exit. We do not block on `wait()` here
            // because Drop must not perform async I/O.
            let _ = child.start_kill();
        }
    }
}

/// Spawn `ssh -R <daemon_port>:127.0.0.1:<daemon_port>` as a background
/// child process. The tunnel runs for the lifetime of the returned
/// [`SshReverseTunnel`].
///
/// The function does NOT wait for the tunnel to be fully established
/// before returning; ssh's `-o ExitOnForwardFailure=yes` ensures that a
/// forward-bind failure produces an early exit, and the subsequent
/// `ssh … ah agent start …` call will surface a connection error if the
/// tunnel is not yet ready by the time the agent attempts to dial the
/// daemon.
///
/// Stdio is set to `Stdio::null()` so the ssh control channel does not
/// interfere with the foreground agent's terminal.
pub async fn spawn_ssh_reverse_tunnel(
    ssh: &SshEndpoint,
    daemon_port: u16,
) -> Result<SshReverseTunnel> {
    let argv = build_ssh_reverse_tunnel_args(ssh, daemon_port);

    tracing::info!(
        daemon_port,
        ssh_host = %ssh.host,
        ssh_port = ssh.port,
        "establishing SSH reverse tunnel for host daemon"
    );

    let child = Command::new("ssh")
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "failed to spawn ssh reverse tunnel to {}@{}:{}",
                ssh.user, ssh.host, ssh.port
            )
        })?;

    Ok(SshReverseTunnel {
        child: Some(child),
        daemon_port,
    })
}

/// Run `ah agent start [args]` inside the VM over SSH, foregrounded so
/// the agent inherits the operator's stdin/stdout/stderr.
///
/// Caller is responsible for first creating an [`SshReverseTunnel`] via
/// [`spawn_ssh_reverse_tunnel`] and keeping it alive for the duration of
/// this call. The agent process talks to the host daemon at
/// `http://127.0.0.1:<daemon_port>` inside the VM, which the tunnel
/// maps back to the host's loopback.
///
/// Returns the agent process's exit status. An error is produced only
/// for transport-level failures (ssh failed to spawn, ssh exited
/// abnormally) — a non-zero exit from the agent itself is reported as
/// `Ok(status)` so the caller can decide whether to treat it as an
/// error.
pub async fn run_agent_over_ssh(
    ssh: &SshEndpoint,
    daemon_port: u16,
    args: &AgentStartArgs,
    agent_software: AgentSoftware,
) -> Result<std::process::ExitStatus> {
    let (argv, remote_cmd) = build_ssh_agent_exec_argv(ssh, daemon_port, args, agent_software);

    tracing::info!(
        daemon_port,
        ssh_host = %ssh.host,
        ssh_port = ssh.port,
        agent = ?agent_software,
        "running agent in VM over SSH with AH_DAEMON_URL"
    );
    tracing::debug!(remote_cmd = %remote_cmd, "remote shell command for in-VM agent");

    let status = Command::new("ssh")
        .args(&argv)
        // Inherit stdio so the agent's PTY output reaches the user's
        // terminal, preserving the "agent inherits user environment"
        // property documented in Dev-VM-Sessions.md.
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .await
        .with_context(|| {
            format!(
                "failed to spawn ssh agent invocation to {}@{}:{}",
                ssh.user, ssh.host, ssh.port
            )
        })?;

    Ok(status)
}

/// Run the host-daemon-driven Dev-VM session end-to-end:
///
/// 1. Resolve the VM's SSH endpoint.
/// 2. Ensure the host daemon is running and discover its REST port
///    ([`ah_daemon::current_port`]).
/// 3. Open the reverse tunnel.
/// 4. (M5) scp the `ah-vm-cred-bootstrap` script into the VM at
///    [`REMOTE_BOOTSTRAP_PATH`]. The script will be invoked by the
///    remote shell command built by [`build_remote_agent_command`]
///    just before `ah agent start`. Once the AH base image ships the
///    script at `/usr/local/libexec/ah/ah-vm-cred-bootstrap` this scp
///    becomes redundant — but harmless.
/// 5. Foreground `ah agent start [args]` inside the VM (the remote
///    shell command also runs the bootstrap script first).
/// 6. Tear down the tunnel and return.
///
/// This is the M4 runner extended with M5's credential-mount bootstrap.
pub async fn run_vm_task_via_host_daemon(
    orchestrator: &dyn ah_vm::VmOrchestrator,
    vm_id: &ah_vm::VmId,
    args: &AgentStartArgs,
    agent_software: AgentSoftware,
) -> Result<()> {
    let ssh = orchestrator
        .ssh_endpoint(vm_id)
        .with_context(|| format!("failed to resolve SSH endpoint for VM '{vm_id}'"))?;

    let daemon_port = ah_daemon::current_port()
        .await
        .context("failed to discover host daemon REST port")?;

    let _tunnel = spawn_ssh_reverse_tunnel(&ssh, daemon_port)
        .await
        .context("failed to start SSH reverse tunnel for host daemon")?;

    // M5: scp the cred-bootstrap script into the VM before invoking
    // the agent. The handle keeps the local tempfile alive until scp
    // is done; once that finishes the local tempfile is no longer
    // needed (the remote copy lives at REMOTE_BOOTSTRAP_PATH).
    let _bootstrap_local = upload_bootstrap_script(&ssh)
        .await
        .context("failed to upload ah-vm-cred-bootstrap script to VM")?;

    let status = run_agent_over_ssh(&ssh, daemon_port, args, agent_software)
        .await
        .context("in-VM agent invocation failed")?;

    // Tunnel is dropped here; the agent's session id (if any) is owned
    // by the host daemon and reachable via `ah session view` per
    // Dev-VM-Sessions.md.
    if !status.success() {
        return Err(anyhow!(
            "in-VM agent exited with status {}",
            status.code().map(|c| c.to_string()).unwrap_or_else(|| "<signal>".into())
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Unit tests — argv construction only (no real ssh / VM required).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    fn test_ssh() -> SshEndpoint {
        SshEndpoint {
            host: "127.0.0.1".to_string(),
            port: 2222,
            user: "admin".to_string(),
            identity_file: Some(PathBuf::from("/tmp/test_id_ed25519")),
        }
    }

    #[test]
    fn reverse_tunnel_argv_contains_r_flag_with_matching_ports() {
        let ssh = test_ssh();
        let argv = build_ssh_reverse_tunnel_args(&ssh, 9911);

        // -R <port>:127.0.0.1:<port> must appear adjacent in the argv.
        let mut found_r = false;
        for w in argv.windows(2) {
            if w[0] == OsStr::new("-R") && w[1] == OsStr::new("9911:127.0.0.1:9911") {
                found_r = true;
                break;
            }
        }
        assert!(
            found_r,
            "expected `-R 9911:127.0.0.1:9911` in argv, got {:?}",
            argv
        );
    }

    #[test]
    fn reverse_tunnel_argv_includes_identity_and_user_at_host() {
        let ssh = test_ssh();
        let argv = build_ssh_reverse_tunnel_args(&ssh, 9911);

        assert!(
            argv.iter().any(|s| s == OsStr::new("/tmp/test_id_ed25519")),
            "identity file must be included"
        );
        assert!(
            argv.iter().any(|s| s == OsStr::new("admin@127.0.0.1")),
            "user@host must be the final destination"
        );
        assert_eq!(
            argv.last().expect("argv non-empty"),
            OsStr::new("admin@127.0.0.1"),
            "destination must be the LAST argv element so ssh treats it as the target"
        );
    }

    #[test]
    fn reverse_tunnel_argv_is_foreground_no_dash_f() {
        let ssh = test_ssh();
        let argv = build_ssh_reverse_tunnel_args(&ssh, 9911);
        assert!(
            !argv.iter().any(|s| s == OsStr::new("-f")),
            "tunnel must run in foreground so SshReverseTunnel::drop can reap it"
        );
        assert!(
            argv.iter().any(|s| s == OsStr::new("-N")),
            "tunnel must use -N (no remote command)"
        );
    }

    #[test]
    fn reverse_tunnel_argv_sets_exit_on_forward_failure() {
        let ssh = test_ssh();
        let argv = build_ssh_reverse_tunnel_args(&ssh, 9911);
        assert!(
            argv.iter().any(|s| s == OsStr::new("ExitOnForwardFailure=yes")),
            "tunnel must exit fast if port-forward bind fails"
        );
    }

    #[test]
    fn shell_quote_handles_embedded_quotes_and_spaces() {
        assert_eq!(shell_quote("simple"), "'simple'");
        assert_eq!(shell_quote("with space"), "'with space'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(
            shell_quote("multi 'quoted' word"),
            r"'multi '\''quoted'\'' word'"
        );
    }
}
