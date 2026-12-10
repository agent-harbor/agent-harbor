// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenSSH `StreamLocalForward` (AF_UNIX socket forwarding) helper.
//!
//! This module layers a Unix-domain-socket forward on top of the existing
//! [`ControlMaster`](crate::control_master::ControlMaster) multiplexed SSH
//! connection. It is the transport primitive behind SSH remote sessions
//! (`specs/SSH-Remote-Sessions.md`, §4.3): a daemon listens on a
//! *remote* Unix socket, and we forward it to a *local* Unix socket so a local
//! client (the interpose shim, an `agentharborfs-client`, …) connects to the local
//! socket exactly as it would to a local daemon.
//!
//! # Why a separate `ssh -L` process
//!
//! OpenSSH implements `StreamLocalForward` by binding the local AF_UNIX socket
//! and proxying every accepted connection to the remote socket over the SSH
//! channel. We launch a dedicated `ssh -N -L <local>:<remote>` process that
//! rides the ControlMaster socket (so it does *not* re-authenticate or open a
//! second TCP connection — it multiplexes onto the existing master). When the
//! forward is dropped, the child is killed and the local socket is removed.
//!
//! # Argv construction is unit-testable without SSH
//!
//! [`build_streamlocal_forward_argv`] is a pure function: given the host, the
//! ControlMaster socket path, and the local/remote socket paths, it returns the
//! exact `ssh` argument vector. The Layer-1 unit test asserts on this argv with
//! no real SSH (see `remote_streamlocal_forward_argv_unit`).

use crate::config::{AuthMethod, RemoteHost, SshConfig};
use crate::control_master::IDENTITIES_ONLY;
use crate::error::{RemoteExecError, Result};
use crate::ssh::ssh_binary;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::time::sleep;
use tracing::{debug, info, warn};

/// Build the `ssh` argument vector (excluding the leading program name) that
/// establishes an AF_UNIX `StreamLocalForward` over an existing ControlMaster.
///
/// The resulting command, when run as `ssh <argv...>`, binds `local_socket`
/// locally and forwards every connection to `remote_socket` on the host. It
/// rides the ControlMaster at `control_path` (`ControlMaster=no` so it reuses
/// the master rather than creating one) and never runs a remote command
/// (`-N`), staying in the foreground (no `-f`) so the parent owns the child's
/// lifetime.
///
/// The argv shape (order matters for the unit test):
///
/// ```text
/// [ -p <port>?,                       // only when port != 22
///   -o ConnectTimeout=<secs>,
///   -o StrictHostKeyChecking=no,      // only when disable_host_key_check
///   -o UserKnownHostsFile=/dev/null,  // only when disable_host_key_check
///   -i <key>, -o IdentitiesOnly=yes,         // only for KeyFile auth
///   -o PasswordAuthentication=no,            // only for KeyFile auth
///   -o ControlPath=<control_path>, -o ControlMaster=no,
///   -o BatchMode=yes,
///   -N,
///   -L <local_socket>:<remote_socket>,
///   <user@host> ]
/// ```
///
/// Note: `-L /local.sock:/remote.sock` (with absolute paths on both sides) is
/// OpenSSH's syntax for an AF_UNIX↔AF_UNIX StreamLocalForward; no explicit
/// `StreamLocalForward` keyword is required, and OpenSSH treats this `-L`
/// spelling as a local-socket forward.
pub fn build_streamlocal_forward_argv(
    host: &RemoteHost,
    config: &SshConfig,
    control_path: &Path,
    local_socket: &Path,
    remote_socket: &Path,
) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::new();

    macro_rules! push {
        ($s:expr) => {
            argv.push(OsString::from($s))
        };
    }

    // Non-default port.
    if host.port != 22 {
        push!("-p");
        push!(host.port.to_string());
    }

    // Connection timeout.
    push!("-o");
    push!(format!(
        "ConnectTimeout={}",
        config.connect_timeout.as_secs()
    ));

    // Host-key checking (test environments disable it).
    if config.disable_host_key_check {
        push!("-o");
        push!("StrictHostKeyChecking=no");
        push!("-o");
        push!("UserKnownHostsFile=/dev/null");
    }

    // Authentication. Password auth is handled by the caller wrapping the
    // program in `sshpass`; here we only add the key-file flags.
    if let AuthMethod::KeyFile { path } = &host.auth {
        push!("-i");
        push!(path.display().to_string());
        // Offer only the named key, not every ssh-agent key first.
        push!("-o");
        push!(IDENTITIES_ONLY);
        push!("-o");
        push!("PasswordAuthentication=no");
    }

    // Ride the existing ControlMaster (do not create a new master).
    push!("-o");
    push!(format!("ControlPath={}", control_path.display()));
    push!("-o");
    push!("ControlMaster=no");

    // No interactive prompts.
    push!("-o");
    push!("BatchMode=yes");

    // No remote command; just hold the forward open.
    push!("-N");

    // The forward spec itself (AF_UNIX local:remote).
    push!("-L");
    push!(format!(
        "{}:{}",
        local_socket.display(),
        remote_socket.display()
    ));

    // Destination.
    push!(host.connection_string());

    argv
}

/// A live AF_UNIX socket forward established over an existing ControlMaster.
///
/// Construct one with [`StreamLocalForward::open`]. The forward owns the local
/// socket file and the background `ssh -N -L` process; dropping it (or calling
/// [`StreamLocalForward::close`]) kills the child and removes the local socket.
/// The struct is disconnect-safe: teardown is best-effort and idempotent.
pub struct StreamLocalForward {
    child: Option<Child>,
    local_socket: PathBuf,
    remote_socket: PathBuf,
}

impl StreamLocalForward {
    /// Open a StreamLocalForward from `local_socket` to `remote_socket` over the
    /// ControlMaster at `control_path`.
    ///
    /// Spawns `ssh <argv...>` (see [`build_streamlocal_forward_argv`]), wrapped
    /// in `sshpass` when the host uses password auth, then waits up to
    /// `connect_timeout` for the local socket file to appear (OpenSSH binds it
    /// once the forward is live). The `ssh` binary honours the
    /// `AH_REMOTE_EXEC_SSH_BINARY` override used elsewhere in this crate.
    ///
    /// # Errors
    ///
    /// Returns an error if the `ssh` process fails to spawn or the local socket
    /// does not appear within the timeout (e.g. the remote socket does not
    /// exist or the master is dead).
    pub async fn open(
        host: &RemoteHost,
        config: &SshConfig,
        control_path: &Path,
        local_socket: &Path,
        remote_socket: &Path,
    ) -> Result<Self> {
        // A stale local socket file would make OpenSSH refuse to bind.
        let _ = std::fs::remove_file(local_socket);

        let argv =
            build_streamlocal_forward_argv(host, config, control_path, local_socket, remote_socket);

        let mut cmd = match &host.auth {
            AuthMethod::Password { password } => {
                let mut c = Command::new("sshpass");
                c.arg("-p");
                c.arg(password);
                c.arg(ssh_binary());
                c
            }
            _ => Command::new(ssh_binary()),
        };
        cmd.kill_on_drop(true);
        cmd.args(&argv);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::piped());

        debug!(
            local = %local_socket.display(),
            remote = %remote_socket.display(),
            "spawning StreamLocalForward ssh process"
        );

        let mut child = cmd.spawn().map_err(|e| RemoteExecError::ConnectionFailed {
            host: host.host.clone(),
            message: format!("failed to spawn ssh StreamLocalForward: {}", e),
        })?;

        // Wait for the local socket file to appear, polling for the child's
        // early exit so a failed forward surfaces a useful error instead of a
        // bare timeout.
        let deadline = Instant::now() + config.connect_timeout;
        loop {
            if local_socket.exists() {
                info!(
                    local = %local_socket.display(),
                    remote = %remote_socket.display(),
                    "StreamLocalForward is live"
                );
                return Ok(Self {
                    child: Some(child),
                    local_socket: local_socket.to_path_buf(),
                    remote_socket: remote_socket.to_path_buf(),
                });
            }

            // Did the ssh process die early?
            if let Ok(Some(status)) = child.try_wait() {
                let mut stderr = String::new();
                if let Some(mut err) = child.stderr.take() {
                    use tokio::io::AsyncReadExt;
                    let _ = err.read_to_string(&mut stderr).await;
                }
                return Err(RemoteExecError::ConnectionFailed {
                    host: host.host.clone(),
                    message: format!(
                        "ssh StreamLocalForward exited early ({}): {}",
                        status,
                        stderr.trim()
                    ),
                });
            }

            if Instant::now() >= deadline {
                let _ = child.kill().await;
                let _ = std::fs::remove_file(local_socket);
                return Err(RemoteExecError::ConnectionFailed {
                    host: host.host.clone(),
                    message: format!(
                        "timed out waiting for local forward socket {} to appear",
                        local_socket.display()
                    ),
                });
            }

            sleep(Duration::from_millis(25)).await;
        }
    }

    /// Path of the local AF_UNIX socket a client connects to.
    pub fn local_socket(&self) -> &Path {
        &self.local_socket
    }

    /// Path of the remote AF_UNIX socket the forward targets.
    pub fn remote_socket(&self) -> &Path {
        &self.remote_socket
    }

    /// Tear down the forward: kill the `ssh -N -L` process and remove the local
    /// socket file. Idempotent and safe to call more than once.
    pub async fn close(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        if self.local_socket.exists() {
            if let Err(e) = std::fs::remove_file(&self.local_socket) {
                warn!(
                    socket = %self.local_socket.display(),
                    error = %e,
                    "failed to remove local forward socket on close"
                );
            }
        }
    }
}

impl Drop for StreamLocalForward {
    fn drop(&mut self) {
        // Best-effort synchronous teardown. `kill_on_drop(true)` on the child
        // ensures the ssh process is signalled even if `close()` was never
        // awaited; we still remove the local socket here.
        if self.child.is_some() {
            // Dropping the Child triggers kill_on_drop.
            self.child = None;
        }
        let _ = std::fs::remove_file(&self.local_socket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;

    fn key_host() -> RemoteHost {
        RemoteHost::with_key_file(
            "example.com",
            "admin",
            "/keys/id_ed25519",
            OperatingSystem::Linux,
        )
    }

    /// The argv carries the `-L <local>:<remote>` StreamLocalForward spec, the
    /// ControlMaster reuse options, `-N`, and the destination — in that order.
    ///
    /// @tag ah-remote-exec ssh-remote-sessions m1 streamlocal
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn argv_contains_streamlocal_spec_and_control_master() {
        let host = key_host();
        let config = SshConfig::for_testing();
        let argv = build_streamlocal_forward_argv(
            &host,
            &config,
            Path::new("/tmp/cm.sock"),
            Path::new("/tmp/local.sock"),
            Path::new("/run/remote.sock"),
        );
        let strs: Vec<String> = argv.iter().map(|s| s.to_string_lossy().into_owned()).collect();

        // The forward spec.
        let l_idx = strs.iter().position(|s| s == "-L").expect("argv has -L");
        assert_eq!(strs[l_idx + 1], "/tmp/local.sock:/run/remote.sock");

        // ControlMaster reuse.
        assert!(strs.iter().any(|s| s == "ControlPath=/tmp/cm.sock"));
        assert!(strs.iter().any(|s| s == "ControlMaster=no"));

        // No remote command.
        assert!(strs.iter().any(|s| s == "-N"));

        // Key auth flags.
        let i_idx = strs.iter().position(|s| s == "-i").expect("argv has -i");
        assert_eq!(strs[i_idx + 1], "/keys/id_ed25519");
        // Only the named key is offered, so an ssh-agent holding many keys
        // cannot exhaust sshd's MaxAuthTries before it is tried (issue
        // 2026-11-18, key-file ssh offers the agent's keys first).
        assert!(
            strs.windows(2).any(|w| w[0] == "-o" && w[1] == "IdentitiesOnly=yes"),
            "key-file argv must carry `-o IdentitiesOnly=yes`: {strs:?}"
        );

        // Destination is last.
        assert_eq!(strs.last().unwrap(), "admin@example.com");
    }

    /// A non-default port adds `-p <port>` and host-key checking is disabled in
    /// the testing config.
    ///
    /// @tag ah-remote-exec ssh-remote-sessions m1 streamlocal
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn argv_includes_port_and_hostkey_opts() {
        let host = key_host().with_port(2222);
        let config = SshConfig::for_testing();
        let argv = build_streamlocal_forward_argv(
            &host,
            &config,
            Path::new("/tmp/cm.sock"),
            Path::new("/tmp/local.sock"),
            Path::new("/run/remote.sock"),
        );
        let strs: Vec<String> = argv.iter().map(|s| s.to_string_lossy().into_owned()).collect();

        let p_idx = strs.iter().position(|s| s == "-p").expect("argv has -p");
        assert_eq!(strs[p_idx + 1], "2222");
        assert!(strs.iter().any(|s| s == "StrictHostKeyChecking=no"));
        assert!(strs.iter().any(|s| s == "UserKnownHostsFile=/dev/null"));
    }
}
