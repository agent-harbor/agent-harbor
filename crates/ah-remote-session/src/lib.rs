// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client-side orchestration for SSH remote sessions.
//!
//! This crate ties the SSH transport building blocks into a single lifecycle
//! object, [`RemoteSession`], implementing the M1 deliverables of
//! `specs/SSH-Remote-Sessions.md`:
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
//! 6. **hold** — keep one handshaken FS connection open through the forward
//!    for the session's lifetime, so the daemon's idle clock runs only once
//!    the owner is gone, not while it is between commands (`hold`);
//! 7. **teardown** — [`RemoteSession::close`] drops the forwards, signals the
//!    remote daemon to exit, removes the remote scratch dir, and drops the
//!    ControlMaster. Teardown is idempotent and disconnect-safe.
//!
//! This client orchestration deliberately lives in its own crate (not in
//! `ah-remote-session-daemon`, which is the *remote* binary): the daemon crate
//! must stay deployable as a standalone artifact with no SSH-client
//! dependencies, while this crate depends on `ah-remote-exec` for the transport.

#![deny(missing_docs)]

pub mod deploy;
mod hold;
pub mod launch;
pub mod probe;

use ah_remote_exec::{
    RemoteExecutor, RemoteHost, Result, SshConfig, SshRemoteExecutor, StreamLocalForward,
};
pub use ah_remote_session_daemon::ServerMode;
use std::path::PathBuf;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Default idle timeout for a daemon launched through [`RemoteSession`].
///
/// Managed sessions never launch an immortal daemon. Callers that omit
/// [`RemoteSessionConfig::idle_timeout_secs`] receive this one-hour policy;
/// standalone daemon operators may still explicitly opt out at the daemon CLI.
pub const DEFAULT_MANAGED_IDLE_TIMEOUT_SECS: u64 = 60 * 60;

/// Largest idle timeout accepted for a daemon launched through [`RemoteSession`].
///
/// Seven days is deliberately generous for intermittently active development
/// sessions while still rejecting values that are operationally equivalent to
/// disabling cleanup. A live connection pauses the idle clock, so this limit
/// does not cap the duration of an active session, and a [`RemoteSession`]
/// holds one open from `open()` until it is closed or dropped.
pub const MAX_MANAGED_IDLE_TIMEOUT_SECS: u64 = 7 * 24 * 60 * 60;

/// Configuration for opening a [`RemoteSession`].
#[derive(Debug, Clone)]
pub struct RemoteSessionConfig {
    /// The remote host to connect to.
    pub host: RemoteHost,
    /// SSH transport configuration (ControlMaster is required and is forced on).
    pub ssh_config: SshConfig,
    /// Local path of the `ah-remote-session-daemon` binary to deploy.
    pub daemon_binary: PathBuf,
    /// Local path of the `agentharborfs-interpose-shim` shared library to deploy
    /// alongside the daemon. When set, it is uploaded to the remote scratch dir
    /// and wired into the daemon via `--fs-shim-path` so command-exec children
    /// preload it and share the agent's `FsCore` over the daemon's loopback FS
    /// socket (§4.6). When `None`, command-exec children run without FS
    /// interpose (used only when no shim is available).
    ///
    /// **In-place mode (the default) ignores this**: the shim is NOT deployed,
    /// because the command-exec children act directly on the real remote FS and
    /// need no FS interpose (SSH-Remote-Sessions §1.1). It is deployed only for
    /// `agentharborfs`/`sandbox` modes.
    pub fs_shim_binary: Option<PathBuf>,
    /// Idle timeout override in seconds for the managed remote daemon.
    ///
    /// `None` resolves to [`DEFAULT_MANAGED_IDLE_TIMEOUT_SECS`]. Explicit values
    /// must be between 1 and [`MAX_MANAGED_IDLE_TIMEOUT_SECS`] inclusive; zero
    /// is rejected rather than silently disabling cleanup. The lower-level
    /// standalone daemon CLI retains its explicit no-timeout mode for operators
    /// that supervise its complete lifecycle themselves.
    pub idle_timeout_secs: Option<u64>,
    /// Server backend mode (SSH-Remote-Sessions §1.1). The spec default is
    /// [`ServerMode::InPlace`]; construct with `ServerMode::default()` for it.
    pub mode: ServerMode,
    /// Remote working directory the session operates in (in-place real-FS root /
    /// overlay root). `None` leaves the daemon's default.
    pub workdir: Option<String>,
    /// How the daemon (and shim) binaries are sourced (SSH-Remote-Sessions §4.3):
    /// SCP-upload a local artifact, download it from a release URL **on the
    /// target**, or [`Auto`](deploy::ProvisionSource::Auto) (local-if-available-
    /// else-download). Defaults to `Auto` with no download fallback, which is the
    /// historical SCP-only behavior.
    pub provision_source: deploy::ProvisionSource,
    /// Optional routing-witness nonce forwarded to the remote daemon's
    /// `--command-exec-nonce`. The daemon injects it into every command-exec
    /// child's environment as `AH_REMOTE_EXEC_NONCE=<value>`. `None` (the
    /// default and production behavior) injects nothing. Tests set a fresh
    /// random value and assert a probed marker contains it, proving a command
    /// executed THROUGH the daemon rather than coincidentally landing on a
    /// shared (loopback) filesystem.
    pub command_exec_nonce: Option<String>,
}

impl RemoteSessionConfig {
    /// Set the [`provision_source`](Self::provision_source) (builder-style).
    pub fn with_provision_source(mut self, source: deploy::ProvisionSource) -> Self {
        self.provision_source = source;
        self
    }
}

/// A live remote session: connected, daemon deployed + launched, sockets
/// forwarded locally.
///
/// Obtain one with [`RemoteSession::open`]. The forwarded local socket paths are
/// available via [`RemoteSession::local_fs_socket`] /
/// [`RemoteSession::local_command_exec_socket`]; a local client connects to
/// those exactly as it would to a local daemon. Call [`RemoteSession::close`]
/// for eager local and remote teardown. Dropping an unclosed value tears down
/// local SSH resources synchronously and leaves bounded remote cleanup to the
/// managed idle timeout.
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
    /// The FS connection that keeps the daemon's idle clock paused while this
    /// value owns the session (see [`hold`]). Released before teardown and on
    /// drop; re-opened after a reconnect.
    hold: Option<hold::SessionHold>,
    local_socket_dir: Option<tempfile::TempDir>,
    /// SHA-256 of the daemon binary deployed for this session — checksum-pinned
    /// provenance the caller can record/verify (M7).
    daemon_sha256: String,
    idle_timeout_secs: u64,
    closed: bool,
}

impl RemoteSession {
    /// Open a remote session: connect, probe, deploy, launch, and forward.
    pub async fn open(config: RemoteSessionConfig) -> Result<Self> {
        // Resolve and validate the managed cleanup policy before constructing an
        // SSH executor or creating any local/remote side effects. In particular,
        // `Some(0)` must never reach the daemon CLI, where zero means opt out.
        let idle_timeout_secs = resolve_managed_idle_timeout(config.idle_timeout_secs)?;
        let RemoteSessionConfig {
            host,
            mut ssh_config,
            daemon_binary,
            fs_shim_binary,
            idle_timeout_secs: _,
            mode,
            workdir,
            provision_source,
            command_exec_nonce,
        } = config;

        // In-place mode (the default, §1.1) does NOT deploy the interpose shim:
        // command-exec children act directly on the real remote FS, so no FS
        // interpose is needed. Only the agentharborfs/sandbox overlay modes deploy it.
        let fs_shim_binary = match mode {
            ServerMode::InPlace => None,
            ServerMode::AgentHarborFs => fs_shim_binary,
        };
        let mode_flag = match mode {
            ServerMode::InPlace => "in-place",
            ServerMode::AgentHarborFs => "agentharborfs",
        };

        // ControlMaster is mandatory: the forwards ride it.
        ssh_config.use_control_master = true;
        // ...and their local listeners live in it, so its `ControlPersist`
        // must not end it before the daemon idles out (see
        // `forward_control_persist`).
        ssh_config.control_master_persist =
            forward_control_persist(ssh_config.control_master_persist, idle_timeout_secs);

        info!(host = %host.connection_string(), "opening remote session");
        let executor = SshRemoteExecutor::new(host.clone(), ssh_config.clone()).await?;

        // Probe OS/arch (selects the daemon artifact for multi-arch deployers).
        let platform = probe::probe_platform(&executor).await?;
        debug!(?platform, artifact = %platform.daemon_artifact(), "probed remote platform");

        // Prefer a bundled *portable* per-arch daemon matching the JUST-probed
        // arch. A Nix-installed `ah` ships a fully-static (musl) daemon under
        // `libexec/agent-harbor/ah-remote-session-daemon-<arch>-<os>`; the config's
        // default `daemon_binary` is the glibc build dynamically linked against the
        // Nix ld-linux, which cannot exec on a stock remote. The explicit
        // `AH_REMOTE_SESSION_DAEMON_BIN` override and a direct `daemon_binary`
        // (used by tests, and by cargo/dev builds with no bundle) win when no
        // portable artifact is discoverable — `resolve_portable_daemon` returns
        // `None` in those cases, leaving `daemon_binary` unchanged byte-for-byte.
        let daemon_binary = match probe::resolve_portable_daemon(&platform) {
            Some(portable) => {
                info!(
                    portable = %portable.display(),
                    artifact = %platform.daemon_artifact(),
                    "using bundled portable remote-session daemon"
                );
                portable
            }
            None => daemon_binary,
        };

        // Per-session remote scratch dir under the user's home.
        let session_id = uuid_like();
        let scratch_dir = format!("/tmp/ah-remote-session-{session_id}");
        executor
            .exec(
                &format!("mkdir -p {dir} && chmod 0700 {dir}", dir = sh(&scratch_dir)),
                Duration::from_secs(15),
            )
            .await?;

        // Provision the daemon binary into the scratch dir (checksum-verified):
        // SCP-upload the local artifact, or download it on the target from a
        // release URL, per `provision_source` (§4.3).
        let remote_binary = format!("{scratch_dir}/ah-remote-session-daemon");
        let method = deploy::provision_daemon(
            &executor,
            "ah-remote-session-daemon",
            Some(daemon_binary.as_path()),
            &provision_source,
            &remote_binary,
        )
        .await?;
        debug!(?method, "daemon provision complete");

        // Checksum-pinned provenance of the exact binary now serving this
        // session (M7). For an upload it is the local file's hash; for a download
        // it is the verified expected checksum (already enforced on the target).
        let daemon_sha256 = match (&method, deploy::provisioned_sha256(&provision_source)) {
            (deploy::ProvisionMethod::LocalUpload(_), _) => {
                deploy::sha256_file(&daemon_binary).unwrap_or_default()
            }
            (_, Some(expected)) => expected,
            _ => deploy::remote_sha256(&executor, &remote_binary).await?.unwrap_or_default(),
        };

        // Deploy the FS interpose shim alongside the daemon (checksum-verified)
        // so command-exec children share the agent's FsCore via the daemon's
        // loopback socket (§4.6). Without this, remote commands run with NO FS
        // interpose and cannot see files the agent wrote through the forwarded
        // FS. For a loopback session the local shim is ABI-compatible with the
        // remote child, so we deploy the same artifact the local agent preloads.
        let remote_fs_shim = match &fs_shim_binary {
            Some(shim) => {
                let remote_shim = format!("{scratch_dir}/agentharborfs-interpose-shim");
                // The shim provisions from its local path (see
                // `shim_provision_source`); the daemon's download checksum cannot
                // be reused for the shim artifact.
                let shim_source = deploy::shim_provision_source(&provision_source);
                let method = deploy::provision_daemon(
                    &executor,
                    "agentharborfs-interpose-shim",
                    Some(shim.as_path()),
                    &shim_source,
                    &remote_shim,
                )
                .await?;
                debug!(?method, remote = %remote_shim, "fs interpose shim provision complete");
                Some(remote_shim)
            }
            None => {
                warn!(
                    "no FS interpose shim configured for the remote session; \
                     command-exec children will run WITHOUT FS interpose and will \
                     not share the agent's forwarded FsCore"
                );
                None
            }
        };

        // Launch the daemon detached and capture the ready line.
        let launch_opts = launch::LaunchOptions {
            remote_binary,
            scratch_dir: scratch_dir.clone(),
            fs_socket: format!("{scratch_dir}/fs.sock"),
            command_exec_socket: format!("{scratch_dir}/command-exec.sock"),
            idle_timeout_secs: Some(idle_timeout_secs),
            fs_shim_path: remote_fs_shim,
            mode: mode_flag.to_string(),
            workdir: workdir.clone(),
            command_exec_nonce: command_exec_nonce.clone(),
            ready_timeout: launch::DEFAULT_READY_TIMEOUT,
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

        let mut session = Self {
            executor,
            host,
            ssh_config,
            scratch_dir,
            daemon_pid: launched.pid,
            remote_fs_socket: launched.fs_socket,
            remote_command_exec_socket: launched.command_exec_socket,
            fs_forward: Some(fs_forward),
            command_exec_forward: Some(command_exec_forward),
            hold: None,
            local_socket_dir: Some(local_socket_dir),
            daemon_sha256,
            idle_timeout_secs,
            closed: false,
        };

        // Hold the session open before handing it to the caller. Until this
        // connection lands the daemon's idle clock is running, so it is taken
        // immediately; everything the caller does afterwards (agent start-up,
        // a first command minutes later on a loaded host) happens with the
        // clock paused. A hold that cannot be opened means the FS forward does
        // not reach the daemon, so the session would not be usable anyway:
        // tear it down eagerly rather than leave it to the idle backstop.
        if let Err(e) = session.open_hold().await {
            warn!(error = %e, "could not hold the remote session open; closing it");
            let _ = session.close().await;
            return Err(e);
        }

        Ok(session)
    }

    /// Open (or re-open) the [`hold::SessionHold`] on the forwarded FS socket.
    async fn open_hold(&mut self) -> Result<()> {
        self.hold.take();
        let local_fs = self
            .fs_forward
            .as_ref()
            .ok_or_else(|| {
                ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                    "FS forward missing; cannot hold the remote session open"
                ))
            })?
            .local_socket()
            .to_path_buf();
        let hold = tokio::task::spawn_blocking(move || {
            hold::SessionHold::open(&local_fs, hold::HOLD_HANDSHAKE_TIMEOUT)
        })
        .await
        .map_err(|e| {
            ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!("session hold task failed: {e}"))
        })?
        .map_err(ah_remote_exec::RemoteExecError::Other)?;
        debug!("remote session hold established");
        self.hold = Some(hold);
        Ok(())
    }

    /// Stop holding the remote daemon's idle clock paused, without closing the
    /// session.
    ///
    /// For an owner that hands the session to processes it does not track
    /// (the detached `ah task --remote` launcher): once released, the daemon
    /// is reclaimed by its idle timeout after the last forwarded connection
    /// closes, exactly as for a dropped session. A later
    /// [`ensure_connected`](Self::ensure_connected) takes a new hold.
    pub fn release_hold(&mut self) {
        self.hold.take();
    }

    /// Whether this session currently holds the remote daemon's idle clock
    /// paused (its hold connection is open and the daemon end is connected).
    ///
    /// It turns false when the transport or the daemon goes away;
    /// [`ensure_connected`](Self::ensure_connected) re-establishes it.
    pub fn holds_daemon(&self) -> bool {
        self.hold.as_ref().is_some_and(hold::SessionHold::is_alive)
    }

    /// SHA-256 (hex) of the daemon binary deployed for this session — the
    /// checksum-pinned provenance of the code serving it (M7).
    pub fn daemon_sha256(&self) -> &str {
        &self.daemon_sha256
    }

    /// Path of the SSH ControlMaster control socket, if a master is active.
    ///
    /// Exposed for transport-level introspection (and so resilience tests can
    /// drive `ssh -O exit` against the real master to simulate a transient drop).
    pub async fn control_master_socket_path(&self) -> Option<PathBuf> {
        self.executor.control_master_socket_path().await
    }

    /// The `RemoteHost` this session is connected to.
    pub fn host(&self) -> &RemoteHost {
        &self.host
    }

    /// Whether the underlying SSH ControlMaster is currently healthy.
    ///
    /// Probes the actual transport with `ssh -O check` (not just our internal
    /// bookkeeping). The forwards ride this master, so once it reports unhealthy
    /// the forwarded sockets are dead until [`ensure_connected`](Self::ensure_connected)
    /// re-establishes them.
    pub async fn is_connected(&self) -> bool {
        self.executor.control_master_healthy().await
    }

    /// Bounded auto-reconnect on a transient SSH drop (M7, §9).
    ///
    /// If the ControlMaster is still healthy this is a cheap no-op. Otherwise it
    /// attempts, up to `ssh_config.retry.max_attempts` times with the configured
    /// backoff, to:
    ///
    /// 1. re-establish the ControlMaster
    ///    ([`reconnect_control_master`](ah_remote_exec::SshRemoteExecutor::reconnect_control_master)),
    /// 2. confirm the remote daemon process is still alive (a *daemon* crash, as
    ///    opposed to a transient transport blip, is **not** recoverable by
    ///    reconnecting the transport — there is nothing on the far end to forward
    ///    to), and
    /// 3. tear down and re-open both `StreamLocalForward`s over the fresh master,
    ///    so the *same* local socket paths keep working for the caller.
    ///
    /// On success the session is usable again at the unchanged
    /// [`local_fs_socket`](Self::local_fs_socket) /
    /// [`local_command_exec_socket`](Self::local_command_exec_socket) paths. On an
    /// **unrecoverable** drop — the host stays unreachable after every attempt, or
    /// the remote daemon is gone — it returns a clean, truthful error (never a
    /// hang and never a misleading `Ok`).
    ///
    /// This distinguishes *transient* from *unrecoverable*: a transient drop is
    /// one where re-establishing the SSH master succeeds and the daemon PID is
    /// still alive; anything else (master never comes back within the retry
    /// budget, or the daemon PID is dead) is unrecoverable and reported as such.
    pub async fn ensure_connected(&mut self) -> Result<()> {
        if self.closed {
            return Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "remote session is closed; cannot reconnect"
            )));
        }

        // Fast path: master still healthy and forwards still bound. A session
        // is healthy only while it also holds the daemon (without the hold its
        // idle clock is running), but a missing hold over a healthy transport
        // — released, or its channel alone closed — is retaken on the existing
        // forward: the full reconnect below would replace the forwards and cut
        // every connection the caller has in flight through them. If the
        // retake fails (the daemon is gone, or the forward no longer reaches
        // it), the full path diagnoses it.
        if self.executor.control_master_healthy().await && self.forwards_alive() {
            if self.holds_daemon() {
                return Ok(());
            }
            match self.open_hold().await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    warn!(error = %e, "could not retake the session hold; reconnecting");
                }
            }
        }

        let max_attempts = self.ssh_config.retry.max_attempts.max(1);
        let mut last_err: Option<ah_remote_exec::RemoteExecError> = None;

        for attempt in 1..=max_attempts {
            if attempt > 1 {
                let backoff = self.ssh_config.retry.delay_for_attempt(attempt);
                debug!(attempt, ?backoff, "auto-reconnect backoff");
                tokio::time::sleep(backoff).await;
            }

            // 1. Re-establish the SSH ControlMaster. A failure here is the
            //    genuine transport error (host unreachable) — record it and retry.
            if let Err(e) = self.executor.reconnect_control_master().await {
                warn!(attempt, error = %e, "control master reconnect attempt failed");
                last_err = Some(e);
                continue;
            }

            // 2. A recovered transport is useless if the daemon itself died: that
            //    is an *unrecoverable* failure, not a transient blip. Surface it
            //    truthfully instead of re-opening forwards onto a dead socket.
            match self.daemon_alive().await {
                Ok(true) => {}
                Ok(false) => {
                    return Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                        "remote daemon (pid {}) is no longer running after the SSH drop; \
                         the session cannot be recovered by reconnecting the transport",
                        self.daemon_pid
                    )));
                }
                Err(e) => {
                    // Could not even ask the remote — treat as a transient
                    // transport failure and retry.
                    warn!(attempt, error = %e, "could not probe remote daemon liveness");
                    last_err = Some(e);
                    continue;
                }
            }

            // 3. Re-open the forwards over the fresh master.
            match self.reopen_forwards().await {
                Ok(()) => {
                    info!(
                        attempt,
                        "remote session reconnected after transient SSH drop"
                    );
                    return Ok(());
                }
                Err(e) => {
                    warn!(attempt, error = %e, "re-opening forwards after reconnect failed");
                    last_err = Some(e);
                    continue;
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "remote session could not be re-established within {} attempt(s); \
                 the SSH drop is unrecoverable",
                max_attempts
            ))
        }))
    }

    /// Are both forwarded local sockets still present on disk? The `ssh -N -L`
    /// processes remove (or stop binding) their local socket when the master
    /// dies, so a missing socket is a cheap liveness hint.
    fn forwards_alive(&self) -> bool {
        self.fs_forward.as_ref().is_some_and(|f| f.local_socket().exists())
            && self.command_exec_forward.as_ref().is_some_and(|f| f.local_socket().exists())
    }

    /// Probe whether the remote daemon process is still running.
    async fn daemon_alive(&self) -> Result<bool> {
        let out = self
            .executor
            .exec(
                &format!(
                    "kill -0 {} 2>/dev/null && echo alive || echo dead",
                    self.daemon_pid
                ),
                Duration::from_secs(15),
            )
            .await?;
        Ok(out.stdout_trimmed() == "alive")
    }

    /// Tear down and re-open both `StreamLocalForward`s over the current
    /// ControlMaster, reusing the same local socket paths so the caller's
    /// connection targets are unchanged across a reconnect.
    async fn reopen_forwards(&mut self) -> Result<()> {
        let control_path = self.executor.control_master_socket_path().await.ok_or_else(|| {
            ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "ControlMaster socket path unavailable after reconnect"
            ))
        })?;

        let dir = self.local_socket_dir.as_ref().ok_or_else(|| {
            ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "local socket dir missing; cannot re-open forwards"
            ))
        })?;
        let local_fs = dir.path().join("fs.sock");
        let local_cmd = dir.path().join("command-exec.sock");

        // Drop the stale forwards first (kills the dead `ssh -L` children and
        // removes the orphaned local sockets so OpenSSH can re-bind).
        if let Some(mut fwd) = self.fs_forward.take() {
            fwd.close().await;
        }
        if let Some(mut fwd) = self.command_exec_forward.take() {
            fwd.close().await;
        }

        let fs_forward = StreamLocalForward::open(
            &self.host,
            &self.ssh_config,
            &control_path,
            &local_fs,
            &self.remote_fs_socket,
        )
        .await?;
        let command_exec_forward = StreamLocalForward::open(
            &self.host,
            &self.ssh_config,
            &control_path,
            &local_cmd,
            &self.remote_command_exec_socket,
        )
        .await?;

        self.fs_forward = Some(fs_forward);
        self.command_exec_forward = Some(command_exec_forward);

        // The old hold rode the dropped forward; take a fresh one so the idle
        // clock pauses again now that the session is usable.
        self.open_hold().await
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

        // 0. Release the hold. The daemon is signalled below, so this only
        //    matters if that signal cannot be delivered: the idle timeout then
        //    reclaims the daemon instead of waiting on a held connection.
        self.hold.take();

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
        Ok(())
    }
}

impl Drop for RemoteSession {
    fn drop(&mut self) {
        if !self.closed {
            // Best-effort synchronous teardown of the local forwards and
            // ControlMaster. Drop cannot run the async remote SIGTERM path, so
            // the mandatory managed idle timeout is the remote cleanup backstop.
            // Merely losing SSH does not send a lifecycle signal to the detached
            // daemon; once forwarded connections (the hold among them) close,
            // its idle clock advances.
            warn!(
                idle_timeout_secs = self.idle_timeout_secs,
                "RemoteSession dropped without close(); local SSH resources are being torn \
                 down and the remote daemon will self-clean after its bounded idle timeout"
            );
            self.hold.take();
            self.fs_forward.take();
            self.command_exec_forward.take();
            self.local_socket_dir.take();
        }
    }
}

/// Resolve the managed-daemon cleanup policy without performing side effects.
fn resolve_managed_idle_timeout(requested: Option<u64>) -> Result<u64> {
    let seconds = requested.unwrap_or(DEFAULT_MANAGED_IDLE_TIMEOUT_SECS);
    validate_managed_idle_timeout(seconds)
}

/// Validate an already-resolved managed timeout for lower-level launch callers.
pub(crate) fn validate_managed_idle_timeout(seconds: u64) -> Result<u64> {
    if !(1..=MAX_MANAGED_IDLE_TIMEOUT_SECS).contains(&seconds) {
        return Err(ah_remote_exec::RemoteExecError::InvalidConfig {
            message: format!(
                "remote-session idle timeout must be between 1 and \
                 {MAX_MANAGED_IDLE_TIMEOUT_SECS} seconds for managed sessions; got {seconds}. \
                 Use the standalone ah-remote-session-daemon CLI only when an external \
                 supervisor owns an explicit no-timeout lifecycle"
            ),
        });
    }
    Ok(seconds)
}

/// The `ControlPersist` a session's ControlMaster is started with: the
/// configured value, raised to the daemon's managed idle timeout.
///
/// The local end of each forward is a listener inside the ControlMaster: the
/// `ssh -N -L` process that requests it over the master's control socket hands
/// it to the master and exits. A master started with `ControlPersist` exits
/// once that long has passed with no channel open, and its listeners go with
/// it while their socket files stay, so a client then gets `ECONNREFUSED`
/// although the daemon is still running. The daemon's idle clock runs over
/// the same gaps (every connection through a forward is a channel of the
/// master), so with the master persisting at least as long the forwards
/// accept until the daemon has idled out, and an abandoned master still exits.
/// Zero is OpenSSH's "persist indefinitely" and stays as it is.
///
/// <https://man.openbsd.org/ssh_config#ControlPersist>
fn forward_control_persist(configured: Duration, idle_timeout_secs: u64) -> Duration {
    if configured.is_zero() {
        return configured;
    }
    configured.max(Duration::from_secs(idle_timeout_secs))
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

#[cfg(test)]
mod test_log {
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    pub(crate) struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        pub(crate) fn new(test_name: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("test clock before epoch")
                .as_nanos();
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-remote-session");
            fs::create_dir_all(&dir).expect("create remote-session test log directory");
            let path = dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
            let file = File::create(&path).expect("create unique remote-session test log");
            Self { path, file }
        }

        pub(crate) fn record(&mut self, message: impl std::fmt::Display) {
            writeln!(self.file, "{message}").expect("write remote-session test log");
            self.file.flush().expect("flush remote-session test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "remote-session test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::TestLog;

    /// The session's ControlMaster persists at least as long as the daemon's
    /// idle timeout, so its forwards' listeners outlive no-traffic gaps the
    /// daemon survives; a longer configured persist and OpenSSH's indefinite
    /// zero are kept.
    ///
    /// @tag ah-remote-session ssh-remote-sessions lifecycle forwards
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn forward_control_persist_covers_the_idle_timeout() {
        let mut log = TestLog::new("forward_control_persist_covers_the_idle_timeout");
        let cases = [
            (Duration::from_secs(30), 3600, Duration::from_secs(3600)),
            (Duration::from_secs(120), 60, Duration::from_secs(120)),
            (Duration::from_secs(60), 60, Duration::from_secs(60)),
            (Duration::ZERO, 3600, Duration::ZERO),
        ];
        for (configured, idle, expected) in cases {
            let got = forward_control_persist(configured, idle);
            log.record(format!("configured={configured:?} idle={idle} -> {got:?}"));
            assert_eq!(got, expected, "configured={configured:?} idle={idle}");
        }
    }

    /// Managed sessions always resolve to a finite cleanup timeout, and invalid
    /// opt-out/effectively-unbounded values are rejected by the pure policy
    /// resolver that `RemoteSession::open` calls before constructing SSH state.
    ///
    /// @tag ah-remote-session ssh-remote-sessions lifecycle idle-timeout
    /// @spec specs/SSH-Remote-Sessions.md
    #[test]
    fn managed_idle_timeout_policy_is_finite_and_validated() {
        let mut log = TestLog::new("managed_idle_timeout_policy_is_finite_and_validated");
        let default = resolve_managed_idle_timeout(None).expect("default timeout must resolve");
        log.record(format!("resolved default timeout: {default}"));
        assert_eq!(default, DEFAULT_MANAGED_IDLE_TIMEOUT_SECS);
        let command = launch::build_daemon_command(
            &launch::LaunchOptions {
                remote_binary: "/scratch/ah-remote-session-daemon".into(),
                scratch_dir: "/scratch".into(),
                fs_socket: "/scratch/fs.sock".into(),
                command_exec_socket: "/scratch/command-exec.sock".into(),
                idle_timeout_secs: None,
                fs_shim_path: None,
                mode: "in-place".into(),
                workdir: Some("/workspace".into()),
                command_exec_nonce: None,
                ready_timeout: launch::DEFAULT_READY_TIMEOUT,
            },
            default,
        );
        log.record(format!("managed daemon command: {command}"));
        assert!(
            command.contains(&format!("--idle-timeout {default}")),
            "managed launch must wire the resolved finite timeout: {command}"
        );

        let explicit = resolve_managed_idle_timeout(Some(2)).expect("short timeout is valid");
        log.record(format!("resolved explicit timeout: {explicit}"));
        assert_eq!(explicit, 2);

        for invalid in [0, MAX_MANAGED_IDLE_TIMEOUT_SECS + 1, u64::MAX] {
            let error = resolve_managed_idle_timeout(Some(invalid))
                .expect_err("invalid managed timeout must be rejected");
            log.record(format!("rejected {invalid}: {error}"));
            assert!(
                matches!(error, ah_remote_exec::RemoteExecError::InvalidConfig { .. }),
                "invalid timeout must return InvalidConfig: {error}"
            );
        }
    }
}
