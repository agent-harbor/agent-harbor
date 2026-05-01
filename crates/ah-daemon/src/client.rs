// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI-side daemon discovery and on-demand spawn helper.
//!
//! Implements the discovery sequence documented in
//! `Auto-Daemonization.md` §_Discovery sequence (CLI side)_:
//!
//! 1. Read PID file. On parse error or missing → spawn.
//! 2. `kill(pid, 0)` to verify liveness. On dead → spawn (with stale flag).
//! 3. Connect to `control_sock`. On `Ok(stream)` → return.
//! 4. On `ECONNREFUSED` / `ENOENT` → unlink, spawn, retry.
//! 5. After spawn, poll for the PID file and a connectable socket up to
//!    `overall_timeout`. Return the connected stream on success.
//!
//! Behavior parity target: the probe-then-respawn-once retry loop in
//! `crates/ah-cli/src/acp.rs:forward_uds`.

use std::ffi::OsString;
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::net::UnixStream;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::pidfile::{is_pid_alive, read_pid_file_opt};

/// Environment variable that, when set to a truthy value, forces tests to
/// use an in-process daemon entry instead of fork+exec. Generalized from
/// the prior `AH_ACP_TEST_INPROC_DAEMON` flag.
pub const INPROC_ENV_VAR: &str = "AH_DAEMON_INPROC";

const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Inputs for [`ensure_daemon_running`].
///
/// The caller is responsible for constructing the full `setsid()`-detached
/// argv (typically `[ah, --log-file, <log>, daemon, serve, --daemon-child,
/// --pid-file, ..., --control-sock, ..., --idle-timeout, <secs>]`) and any
/// env overrides required to point a freshly spawned daemon at the same
/// PID/socket paths the client is about to probe.
#[derive(Debug, Clone)]
pub struct EnsureDaemonOptions {
    pub pid_file_path: PathBuf,
    pub control_sock_path: PathBuf,
    pub spawn_args: Vec<OsString>,
    pub spawn_env: Vec<(OsString, OsString)>,
    pub overall_timeout: Duration,
}

impl EnsureDaemonOptions {
    pub fn new(pid_file_path: PathBuf, control_sock_path: PathBuf) -> Self {
        Self {
            pid_file_path,
            control_sock_path,
            spawn_args: Vec::new(),
            spawn_env: Vec::new(),
            overall_timeout: Duration::from_secs(5),
        }
    }
}

/// Ensure the unified daemon is running and return a connected stream to
/// its control socket.
///
/// In production this fork+execs `spawn_args` via [`crate::spawn::spawn_detached`]
/// when no usable daemon is found. Tests that want to keep the daemon
/// in-process should use [`ensure_daemon_running_for_tests`] instead.
///
/// When [`INPROC_ENV_VAR`] is set, the production entry deliberately
/// refuses to spawn — preventing tests from accidentally fork-spawning a
/// real daemon.
#[cfg(unix)]
pub async fn ensure_daemon_running(opts: EnsureDaemonOptions) -> Result<UnixStream> {
    if std::env::var(INPROC_ENV_VAR).is_ok() {
        bail!(
            "{} is set but no in-process daemon entry was provided; \
             use ensure_daemon_running_for_tests in test code",
            INPROC_ENV_VAR
        );
    }
    ensure_daemon_running_inner(opts, ProductionSpawner).await
}

#[cfg(not(unix))]
pub async fn ensure_daemon_running(_opts: EnsureDaemonOptions) -> Result<UnixStream> {
    bail!("ensure_daemon_running is not supported on this platform")
}

/// Test-only entry point. The `inproc_daemon` closure is invoked in place
/// of fork+exec when a spawn is required.
#[doc(hidden)]
#[cfg(unix)]
pub async fn ensure_daemon_running_for_tests<F, Fut>(
    opts: EnsureDaemonOptions,
    inproc_daemon: F,
) -> Result<UnixStream>
where
    F: FnOnce(EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    ensure_daemon_running_inner(opts, InProcSpawner { inproc_daemon }).await
}

#[doc(hidden)]
#[cfg(not(unix))]
pub async fn ensure_daemon_running_for_tests<F, Fut>(
    _opts: EnsureDaemonOptions,
    _inproc_daemon: F,
) -> Result<UnixStream>
where
    F: FnOnce(EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    bail!("ensure_daemon_running_for_tests is not supported on this platform")
}

#[cfg(unix)]
trait Spawner {
    fn spawn(self, opts: &EnsureDaemonOptions) -> Result<()>;
}

#[cfg(unix)]
struct ProductionSpawner;

#[cfg(unix)]
impl Spawner for ProductionSpawner {
    fn spawn(self, opts: &EnsureDaemonOptions) -> Result<()> {
        if opts.spawn_args.is_empty() {
            bail!("ensure_daemon_running: spawn_args must not be empty");
        }
        crate::spawn::spawn_detached(opts.spawn_args.clone(), opts.spawn_env.clone())
    }
}

#[cfg(unix)]
struct InProcSpawner<F> {
    inproc_daemon: F,
}

#[cfg(unix)]
impl<F, Fut> Spawner for InProcSpawner<F>
where
    F: FnOnce(EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    fn spawn(self, opts: &EnsureDaemonOptions) -> Result<()> {
        let opts = opts.clone();
        let fut = (self.inproc_daemon)(opts);
        tokio::spawn(async move {
            if let Err(err) = fut.await {
                warn!(?err, "in-process daemon exited with error");
            }
        });
        Ok(())
    }
}

#[cfg(unix)]
async fn ensure_daemon_running_inner<S: Spawner>(
    opts: EnsureDaemonOptions,
    spawner: S,
) -> Result<UnixStream> {
    let deadline = Instant::now() + opts.overall_timeout;

    let needs_spawn = match read_pid_file_opt(&opts.pid_file_path) {
        Ok(Some(pf)) => {
            if is_pid_alive(pf.pid) {
                false
            } else {
                debug!(
                    pid = pf.pid,
                    path = %opts.pid_file_path.display(),
                    "stale PID file (process not alive); will respawn"
                );
                cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
                true
            }
        }
        Ok(None) => true,
        Err(err) => {
            warn!(
                error = %err,
                path = %opts.pid_file_path.display(),
                "PID file unparseable; treating as stale"
            );
            cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
            true
        }
    };

    if !needs_spawn {
        match UnixStream::connect(&opts.control_sock_path).await {
            Ok(stream) => return Ok(stream),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                warn!(
                    sock = %opts.control_sock_path.display(),
                    error = %err,
                    "stale control socket detected; respawning daemon"
                );
                cleanup_stale(&opts.pid_file_path, &opts.control_sock_path).await;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to connect to daemon control socket {}",
                        opts.control_sock_path.display()
                    )
                });
            }
        }
    }

    spawner.spawn(&opts)?;

    wait_for_pid_file(&opts.pid_file_path, deadline).await?;
    connect_with_retry(&opts.control_sock_path, deadline).await
}

#[cfg(unix)]
async fn cleanup_stale(pid_file: &Path, control_sock: &Path) {
    let _ = tokio::fs::remove_file(control_sock).await;
    let _ = tokio::fs::remove_file(pid_file).await;
}

#[cfg(unix)]
async fn wait_for_pid_file(path: &Path, deadline: Instant) -> Result<()> {
    loop {
        if path.exists() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(anyhow!(
                "timed out waiting for daemon PID file at {}",
                path.display()
            ));
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(unix)]
async fn connect_with_retry(path: &Path, deadline: Instant) -> Result<UnixStream> {
    loop {
        match UnixStream::connect(path).await {
            Ok(stream) => return Ok(stream),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(err).with_context(|| {
                        format!(
                            "timed out waiting for daemon control socket {} to become connectable",
                            path.display()
                        )
                    });
                }
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to connect to daemon control socket {}",
                        path.display()
                    )
                });
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    #[serial_test::serial]
    async fn production_entry_refuses_when_inproc_env_set() {
        let prev = std::env::var(INPROC_ENV_VAR).ok();
        // SAFETY: tests in this module are gated by `#[serial_test::serial]`.
        std::env::set_var(INPROC_ENV_VAR, "1");

        let dir = tempfile::tempdir().unwrap();
        let opts = EnsureDaemonOptions::new(
            dir.path().join("daemon.pid"),
            dir.path().join("daemon.sock"),
        );
        let res = ensure_daemon_running(opts).await;

        match prev {
            Some(v) => std::env::set_var(INPROC_ENV_VAR, v),
            None => std::env::remove_var(INPROC_ENV_VAR),
        }

        let err = res.expect_err("production entry must refuse with INPROC env set");
        let msg = format!("{err:#}");
        assert!(
            msg.contains(INPROC_ENV_VAR),
            "expected INPROC env mention in error, got: {msg}"
        );
    }
}
