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
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_ipc::BoxedIpcStream;
use anyhow::{Context, Result, anyhow, bail};
use fs2::FileExt;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::pidfile::{is_pid_alive, read_pid_file_opt};

/// Environment variable that, when set to a truthy value, forces tests to
/// use an in-process daemon entry instead of fork+exec. Generalized from
/// the prior `AH_ACP_TEST_INPROC_DAEMON` flag.
pub const INPROC_ENV_VAR: &str = "AH_DAEMON_INPROC";
/// When set, daemon discovery waits for an existing daemon instead of
/// fork-spawning one on missing/stale PID state. Runner processes use this
/// during hot-upgrade adoption so a transient SIGTERM/rebind gap cannot create
/// an unintended replacement daemon.
pub const NO_AUTOSPAWN_ENV_VAR: &str = "AH_DAEMON_CLIENT_NO_AUTOSPAWN";

const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Default budget a client waits for the daemon to become reachable (PID file
/// written + control socket accepting).
///
/// This must be **generous**: a cold daemon start runs the full sqlx migration
/// set (dozens of fsync-bound statements) before it binds and writes its PID
/// file, and on a host under heavy concurrent load that startup is CPU/IO
/// starved and can take tens of seconds. The daemon *is* making forward
/// progress the whole time, so a client that gives up early (the previous 5s
/// default) fails to reach its own healthy daemon in the field precisely when
/// the machine is busy — the worst time to fail. The daemon's own readiness
/// budget is on the same order, so callers should wait at least this long
/// before concluding the daemon is actually broken.
pub const DEFAULT_DAEMON_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(120);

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
            overall_timeout: DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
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
pub async fn ensure_daemon_running(opts: EnsureDaemonOptions) -> Result<BoxedIpcStream> {
    if std::env::var(INPROC_ENV_VAR).is_ok() {
        bail!(
            "{} is set but no in-process daemon entry was provided; \
             use ensure_daemon_running_for_tests in test code",
            INPROC_ENV_VAR
        );
    }
    ensure_daemon_running_inner(opts, ProductionSpawner).await
}

/// Test-only entry point. The `inproc_daemon` closure is invoked in place
/// of fork+exec when a spawn is required.
#[doc(hidden)]
pub async fn ensure_daemon_running_for_tests<F, Fut>(
    opts: EnsureDaemonOptions,
    inproc_daemon: F,
) -> Result<BoxedIpcStream>
where
    F: FnOnce(EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    ensure_daemon_running_inner(opts, InProcSpawner { inproc_daemon }).await
}

trait Spawner {
    fn spawn(self, opts: &EnsureDaemonOptions) -> Result<()>;
}

struct ProductionSpawner;

impl Spawner for ProductionSpawner {
    fn spawn(self, opts: &EnsureDaemonOptions) -> Result<()> {
        if opts.spawn_args.is_empty() {
            bail!("ensure_daemon_running: spawn_args must not be empty");
        }
        crate::spawn::spawn_detached(opts.spawn_args.clone(), opts.spawn_env.clone())
    }
}

struct InProcSpawner<F> {
    inproc_daemon: F,
}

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

async fn ensure_daemon_running_inner<S: Spawner>(
    opts: EnsureDaemonOptions,
    spawner: S,
) -> Result<BoxedIpcStream> {
    let deadline = Instant::now() + opts.overall_timeout;
    let no_autospawn = std::env::var_os(NO_AUTOSPAWN_ENV_VAR).is_some();

    if no_autospawn {
        debug!(
            pid_file = %opts.pid_file_path.display(),
            control_sock = %opts.control_sock_path.display(),
            "daemon auto-spawn disabled; waiting for daemon to publish pid/control socket"
        );
        return ensure_daemon_running_after_lock(opts, spawner, deadline, true).await;
    }

    let _spawn_lock = acquire_daemon_spawn_lock(&opts.pid_file_path, deadline).await?;
    ensure_daemon_running_after_lock(opts, spawner, deadline, false).await
}

async fn ensure_daemon_running_after_lock<S: Spawner>(
    opts: EnsureDaemonOptions,
    spawner: S,
    deadline: Instant,
    no_autospawn: bool,
) -> Result<BoxedIpcStream> {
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
        match ah_ipc::connect(&opts.control_sock_path).await {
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

    if !no_autospawn {
        spawner.spawn(&opts)?;
    }

    wait_for_pid_file(&opts.pid_file_path, deadline).await?;
    connect_with_retry(&opts.control_sock_path, deadline).await
}

struct DaemonSpawnLock {
    _file: File,
}

async fn acquire_daemon_spawn_lock(pid_file: &Path, deadline: Instant) -> Result<DaemonSpawnLock> {
    let lock_path = pid_file.with_extension("pid.lock");
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create daemon client lock directory {}",
                parent.display()
            )
        })?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("failed to open daemon client lock {}", lock_path.display()))?;

    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(DaemonSpawnLock { _file: file }),
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    bail!(
                        "timed out waiting for daemon client lock {}",
                        lock_path.display()
                    );
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to lock daemon client lock {}", lock_path.display())
                });
            }
        }
    }
}

async fn cleanup_stale(pid_file: &Path, control_sock: &Path) {
    let _ = tokio::fs::remove_file(control_sock).await;
    let _ = tokio::fs::remove_file(pid_file).await;
}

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

async fn connect_with_retry(path: &Path, deadline: Instant) -> Result<BoxedIpcStream> {
    loop {
        match ah_ipc::connect(path).await {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

        // Use `.err().expect()` rather than `.expect_err()` because the Ok
        // type (`BoxedIpcStream` = `Box<dyn IpcStream>`) is not `Debug`,
        // which `Result::expect_err` requires for the Ok branch.
        let err = res.err().expect("production entry must refuse with INPROC env set");
        let msg = format!("{err:#}");
        assert!(
            msg.contains(INPROC_ENV_VAR),
            "expected INPROC env mention in error, got: {msg}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn concurrent_clients_spawn_only_one_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        let control_sock = dir.path().join("daemon.sock");
        let opts = EnsureDaemonOptions {
            pid_file_path: pid_file.clone(),
            control_sock_path: control_sock.clone(),
            spawn_args: vec!["unused-by-inproc-test".into()],
            spawn_env: Vec::new(),
            overall_timeout: Duration::from_secs(5),
        };
        let spawn_count = Arc::new(AtomicUsize::new(0));

        fn spawner(
            spawn_count: Arc<AtomicUsize>,
        ) -> impl FnOnce(
            EnsureDaemonOptions,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send>>
        + Send
        + 'static {
            move |opts: EnsureDaemonOptions| {
                let spawn_count = spawn_count.clone();
                Box::pin(async move {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    if let Some(parent) = opts.control_sock_path.parent() {
                        tokio::fs::create_dir_all(parent).await?;
                    }
                    let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                    tokio::spawn(async move {
                        while let Ok(stream) = listener.accept().await {
                            drop(stream);
                        }
                    });
                    crate::pidfile::write_pid_file_atomic(
                        &opts.pid_file_path,
                        &crate::pidfile::DaemonPidFile {
                            pid: std::process::id(),
                            version: "test".to_string(),
                            started_at: chrono::Utc::now().to_rfc3339(),
                            control_sock: opts.control_sock_path,
                            rest: None,
                            acp_sock: None,
                            task_manager_sock: None,
                        },
                    )?;
                    Ok(())
                })
            }
        }

        let first = ensure_daemon_running_for_tests(opts.clone(), spawner(spawn_count.clone()));
        let second = ensure_daemon_running_for_tests(opts.clone(), spawner(spawn_count.clone()));
        let (first, second) = tokio::join!(first, second);

        drop(first.expect("first client connects"));
        drop(second.expect("second client connects"));
        assert_eq!(
            spawn_count.load(Ordering::SeqCst),
            1,
            "concurrent foreground launchers must converge on one daemon spawn"
        );
    }
}
