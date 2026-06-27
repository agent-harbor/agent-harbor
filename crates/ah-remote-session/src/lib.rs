// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client-side orchestration for SSH remote sessions.
//!
//! This crate ties the SSH transport building blocks into a single lifecycle
//! object, [`RemoteSession`], implementing the M1 deliverables of
//! `specs/Public/SSH-Remote-Sessions.md`:
//!
//! 1. **connect** — establish an [`SshRemoteExecutor`] with a live
//!    ControlMaster (multiplexed connection reused by every later step);
//! 2. **probe** — `uname -sm` over the executor to pick the daemon artifact
//!    ([`probe`]);
//! 3. **deploy** — upload the matching `ah-remote-session-daemon` binary into a
//!    per-session remote scratch dir, verifying the SHA-256 and skipping the
//!    upload when the remote copy already matches ([`deploy`]);
//! 4. **launch** — start the daemon detached and parse its ready line to learn
//!    the remote FS + command-exec socket paths ([`launch`]);
//! 5. **forward** — open AF_UNIX `StreamLocalForward`s over the ControlMaster so
//!    the local client connects to a *local* socket
//!    ([`ah_remote_exec::StreamLocalForward`]);
//! 6. **teardown** — [`RemoteSession::close`] drops the forwards, signals the
//!    remote daemon to exit, removes the remote scratch dir, and drops the
//!    ControlMaster. Teardown is idempotent and disconnect-safe.
//!
//! This client orchestration deliberately lives in its own crate (not in
//! `ah-remote-session-daemon`, which is the *remote* binary): the daemon crate
//! must stay deployable as a standalone artifact with no SSH-client
//! dependencies, while this crate depends on `ah-remote-exec` for the transport.

#![deny(missing_docs)]

pub mod deploy;
pub mod launch;
pub mod probe;

use ah_remote_exec::{
    RemoteExecutor, RemoteHost, Result, SshConfig, SshRemoteExecutor, StreamLocalForward,
};
use std::path::PathBuf;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Configuration for opening a [`RemoteSession`].
#[derive(Debug, Clone)]
pub struct RemoteSessionConfig {
    /// The remote host to connect to.
    pub host: RemoteHost,
    /// SSH transport configuration (ControlMaster is required and is forced on).
    pub ssh_config: SshConfig,
    /// Local path of the `ah-remote-session-daemon` binary to deploy.
    pub daemon_binary: PathBuf,
    /// Optional idle-timeout (seconds) passed to the remote daemon.
    pub idle_timeout_secs: Option<u64>,
}

/// A live remote session: connected, daemon deployed + launched, sockets
/// forwarded locally.
///
/// Obtain one with [`RemoteSession::open`]. The forwarded local socket paths are
/// available via [`RemoteSession::local_fs_socket`] /
/// [`RemoteSession::local_command_exec_socket`]; a local client connects to
/// those exactly as it would to a local daemon. Call [`RemoteSession::close`]
/// (or drop the value) to tear everything down.
pub struct RemoteSession {
    executor: SshRemoteExecutor,
    host: RemoteHost,
    ssh_config: SshConfig,
    scratch_dir: String,
    daemon_pid: u32,
    remote_fs_socket: PathBuf,
    remote_command_exec_socket: PathBuf,
    fs_forward: Option<StreamLocalForward>,
    command_exec_forward: Option<StreamLocalForward>,
    local_socket_dir: Option<tempfile::TempDir>,
    /// SHA-256 of the daemon binary deployed for this session — checksum-pinned
    /// provenance the caller can record/verify (M7).
    daemon_sha256: String,
    closed: bool,
}

impl RemoteSession {
    /// Open a remote session: connect, probe, deploy, launch, and forward.
    pub async fn open(config: RemoteSessionConfig) -> Result<Self> {
        let RemoteSessionConfig {
            host,
            mut ssh_config,
            daemon_binary,
            idle_timeout_secs,
        } = config;

        // ControlMaster is mandatory: the forwards ride it.
        ssh_config.use_control_master = true;

        info!(host = %host.connection_string(), "opening remote session");
        let executor = SshRemoteExecutor::new(host.clone(), ssh_config.clone()).await?;

        // Probe OS/arch (selects the daemon artifact for multi-arch deployers).
        let platform = probe::probe_platform(&executor).await?;
        debug!(?platform, artifact = %platform.daemon_artifact(), "probed remote platform");

        // Per-session remote scratch dir under the user's home.
        let session_id = uuid_like();
        let scratch_dir = format!("/tmp/ah-remote-session-{session_id}");
        executor
            .exec(
                &format!("mkdir -p {dir} && chmod 0700 {dir}", dir = sh(&scratch_dir)),
                Duration::from_secs(15),
            )
            .await?;

        // Deploy the daemon binary into the scratch dir (checksum-verified).
        let remote_binary = format!("{scratch_dir}/ah-remote-session-daemon");
        let outcome = deploy::deploy_daemon(&executor, &daemon_binary, &remote_binary).await?;
        debug!(?outcome, "daemon deploy complete");
        // Checksum-pinned provenance of the exact binary now serving this
        // session (M7); deploy_daemon already verified it matches the remote.
        let daemon_sha256 = deploy::sha256_file(&daemon_binary).unwrap_or_default();

        // Launch the daemon detached and capture the ready line.
        let launch_opts = launch::LaunchOptions {
            remote_binary,
            scratch_dir: scratch_dir.clone(),
            fs_socket: format!("{scratch_dir}/fs.sock"),
            command_exec_socket: format!("{scratch_dir}/command-exec.sock"),
            idle_timeout_secs,
            ready_timeout: Duration::from_secs(20),
        };
        let launched = launch::launch_daemon(&executor, &launch_opts).await?;

        // Forward both sockets over the ControlMaster.
        let control_path = executor.control_master_socket_path().await.ok_or_else(|| {
            ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "ControlMaster socket path unavailable; cannot open StreamLocalForward"
            ))
        })?;

        let local_socket_dir =
            tempfile::Builder::new().prefix("ah-remote-session-").tempdir().map_err(|e| {
                ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                    "failed to create local socket dir: {}",
                    e
                ))
            })?;
        let local_fs = local_socket_dir.path().join("fs.sock");
        let local_cmd = local_socket_dir.path().join("command-exec.sock");

        let fs_forward = StreamLocalForward::open(
            &host,
            &ssh_config,
            &control_path,
            &local_fs,
            &launched.fs_socket,
        )
        .await?;
        let command_exec_forward = StreamLocalForward::open(
            &host,
            &ssh_config,
            &control_path,
            &local_cmd,
            &launched.command_exec_socket,
        )
        .await?;

        info!(
            local_fs = %fs_forward.local_socket().display(),
            local_cmd = %command_exec_forward.local_socket().display(),
            "remote session forwards established"
        );

        Ok(Self {
            executor,
            host,
            ssh_config,
            scratch_dir,
            daemon_pid: launched.pid,
            remote_fs_socket: launched.fs_socket,
            remote_command_exec_socket: launched.command_exec_socket,
            fs_forward: Some(fs_forward),
            command_exec_forward: Some(command_exec_forward),
            local_socket_dir: Some(local_socket_dir),
            daemon_sha256,
            closed: false,
        })
    }

    /// SHA-256 (hex) of the daemon binary deployed for this session — the
    /// checksum-pinned provenance of the code serving it (M7).
    pub fn daemon_sha256(&self) -> &str {
        &self.daemon_sha256
    }

    /// Local AF_UNIX socket forwarding to the remote FS service.
    pub fn local_fs_socket(&self) -> &std::path::Path {
        self.fs_forward.as_ref().expect("session open").local_socket()
    }

    /// Local AF_UNIX socket forwarding to the remote command-exec service.
    pub fn local_command_exec_socket(&self) -> &std::path::Path {
        self.command_exec_forward.as_ref().expect("session open").local_socket()
    }

    /// Remote FS socket path (on the SSH server).
    pub fn remote_fs_socket(&self) -> &std::path::Path {
        &self.remote_fs_socket
    }

    /// Remote command-exec socket path (on the SSH server).
    pub fn remote_command_exec_socket(&self) -> &std::path::Path {
        &self.remote_command_exec_socket
    }

    /// PID of the remote daemon process.
    pub fn daemon_pid(&self) -> u32 {
        self.daemon_pid
    }

    /// The per-session remote scratch directory.
    pub fn scratch_dir(&self) -> &str {
        &self.scratch_dir
    }

    /// Tear down the session: drop forwards, signal the remote daemon to exit,
    /// remove the remote scratch dir, and drop the ControlMaster.
    ///
    /// Idempotent and disconnect-safe: every step is best-effort, so a session
    /// whose SSH link already dropped still completes `close()` without error.
    pub async fn close(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;

        // 1. Drop the local forwards (kills the `ssh -N -L` processes, removes
        //    the local sockets).
        if let Some(mut fwd) = self.fs_forward.take() {
            fwd.close().await;
        }
        if let Some(mut fwd) = self.command_exec_forward.take() {
            fwd.close().await;
        }

        // 2. Signal the remote daemon to exit. SIGTERM triggers its graceful
        //    teardown (removes the remote sockets, reaps children). Best-effort.
        let term = self
            .executor
            .exec(
                &format!("kill -TERM {} 2>/dev/null || true", self.daemon_pid),
                Duration::from_secs(15),
            )
            .await;
        if let Err(e) = term {
            warn!(error = %e, "failed to signal remote daemon on close (link may be down)");
        }

        // 3. Remove the remote scratch dir (the daemon removes its own sockets,
        //    but the ready/log files and the dir remain).
        let rm = self
            .executor
            .exec(
                &format!("rm -rf {} 2>/dev/null || true", sh(&self.scratch_dir)),
                Duration::from_secs(15),
            )
            .await;
        if let Err(e) = rm {
            warn!(error = %e, "failed to remove remote scratch dir on close");
        }

        // 4. Drop the local socket dir.
        self.local_socket_dir.take();

        // 5. Drop the ControlMaster.
        if let Err(e) = self.executor.stop_control_master().await {
            warn!(error = %e, "failed to stop ControlMaster on close");
        }

        info!(host = %self.host.connection_string(), "remote session closed");
        let _ = &self.ssh_config; // retained for potential reconnect (M7).
        Ok(())
    }
}

impl Drop for RemoteSession {
    fn drop(&mut self) {
        if !self.closed {
            // Best-effort synchronous teardown of the forwards. The async
            // remote-signal path cannot run from Drop; the forwards' own Drop
            // kills the ssh processes, and the daemon's idle timeout (when set)
            // or its SSH-disconnect handling reaps it. We log so a caller that
            // forgot to `close()` sees it.
            warn!(
                "RemoteSession dropped without close(); forwards torn down via Drop, \
                 remote daemon will exit on idle timeout / SSH disconnect"
            );
            self.fs_forward.take();
            self.command_exec_forward.take();
            self.local_socket_dir.take();
        }
    }
}

/// Minimal single-quote shell escaping for paths embedded in remote commands.
fn sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A short unique token for the per-session scratch dir name. Avoids a hard
/// dependency on `uuid` here by composing pid + a monotonic nanosecond stamp.
fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{}-{:x}", std::process::id(), nanos)
}
