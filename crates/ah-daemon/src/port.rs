// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `current_port()` — the per-user AH daemon's REST port, spawning the
//! daemon on demand.
//!
//! This is the M2 deliverable from
//! `specs/Public/Dev-VM-Sessions.md` §_Path-forward_: a programmatic
//! primitive that callers (notably M4's `run_vm_task`) use to discover
//! the local daemon's REST endpoint without each call site duplicating
//! the spawn-and-wait logic that `acp.rs::ensure_unified_daemon` and
//! `webui.rs::run_thin` already exercise.
//!
//! Behaviour summary (parity with [`crate::client::ensure_daemon_running`]
//! plus a final PID-file → REST-port projection):
//!
//! 1. Resolve PID-file and control-socket paths (env overrides honored,
//!    platform defaults otherwise).
//! 2. Acquire the per-PID-file advisory lock so concurrent callers
//!    converge on a single spawn (file-lock semantics already in
//!    [`crate::client::ensure_daemon_running`]).
//! 3. If the PID file is missing or its pid is dead, fork+exec
//!    `ah daemon serve --daemon-child …` via
//!    [`crate::spawn::spawn_detached`] (or the test in-proc spawner).
//! 4. Wait up to `overall_timeout` for the PID file to appear and the
//!    control socket to be connectable.
//! 5. Re-read the PID file and return `rest.port` as a `u16`. Errors out
//!    if the running daemon did not advertise a REST endpoint (i.e. was
//!    launched with `--no-rest`).
//!
//! For tests, [`current_port_with_options_for_tests`] accepts a closure
//! that takes the [`CurrentPortOptions`] and produces an in-process
//! "daemon" that writes the expected PID file and binds the control
//! socket. This is the same in-proc-spawner pattern used by
//! [`crate::client::ensure_daemon_running_for_tests`].

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};

use crate::client::{EnsureDaemonOptions, ensure_daemon_running, ensure_daemon_running_for_tests};
use crate::paths::{control_socket_path_from_env_or_default, pid_file_path_from_env_or_default};
use crate::pidfile::read_pid_file;

/// Default deadline for the discovery + spawn round-trip. Generous on purpose:
/// a cold daemon start under heavy load can take tens of seconds (migrations +
/// CPU/IO starvation) while still making progress — see
/// [`crate::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT`].
const DEFAULT_OVERALL_TIMEOUT: Duration = crate::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT;

/// Inputs to [`current_port_with_options`] and
/// [`current_port_with_options_for_tests`].
///
/// Most callers should use [`current_port`], which fills these from the
/// process environment.
#[derive(Debug, Clone)]
pub struct CurrentPortOptions {
    pub pid_file_path: PathBuf,
    pub control_sock_path: PathBuf,
    /// argv used to fork+exec a fresh daemon when none is running.
    /// The first element must be the program path.
    pub spawn_args: Vec<OsString>,
    /// Environment forwarded to the spawned daemon.
    pub spawn_env: Vec<(OsString, OsString)>,
    pub overall_timeout: Duration,
}

impl CurrentPortOptions {
    /// Construct options from the calling process's environment, using
    /// `ah_daemon` defaults for paths and `[current_exe, daemon, serve,
    /// --daemon-child]` as the spawn argv.
    ///
    /// Callers that need to pin paths (tests, sandboxed CLI tools) or
    /// pass extra spawn flags (`--remote-server`, `--idle-timeout`,
    /// `--rest-port`) should construct this struct directly and call
    /// [`current_port_with_options`].
    pub fn from_env() -> Result<Self> {
        let exe = std::env::current_exe().context("locating current executable")?;
        let spawn_args: Vec<OsString> = vec![
            exe.into_os_string(),
            "daemon".into(),
            "serve".into(),
            "--daemon-child".into(),
        ];

        let spawn_env: Vec<(OsString, OsString)> = std::env::vars_os().collect();

        Ok(Self {
            pid_file_path: pid_file_path_from_env_or_default(),
            control_sock_path: control_socket_path_from_env_or_default(),
            spawn_args,
            spawn_env,
            overall_timeout: DEFAULT_OVERALL_TIMEOUT,
        })
    }

    fn to_ensure_options(&self) -> EnsureDaemonOptions {
        EnsureDaemonOptions {
            pid_file_path: self.pid_file_path.clone(),
            control_sock_path: self.control_sock_path.clone(),
            spawn_args: self.spawn_args.clone(),
            spawn_env: self.spawn_env.clone(),
            expected_version: None,
            version_match: crate::client::PayloadVersionMatch::Exact,
            overall_timeout: self.overall_timeout,
        }
    }
}

/// Return the per-user AH daemon's REST port, spawning the daemon if
/// it is not currently running.
///
/// Idempotent: a second call returns the same port without spawning a
/// new daemon, provided the existing daemon is still alive.
///
/// Errors if the daemon cannot be discovered or spawned within
/// [`DEFAULT_OVERALL_TIMEOUT`], or if the running daemon was launched
/// without a REST endpoint (`--no-rest`).
pub async fn current_port() -> Result<u16> {
    let opts = CurrentPortOptions::from_env()?;
    current_port_with_options(opts).await
}

/// Variant of [`current_port`] that accepts caller-supplied paths and
/// spawn argv. Used by tests and by call sites that need to point at a
/// non-default daemon (e.g. one isolated under `AH_HOME=$tmpdir`).
pub async fn current_port_with_options(opts: CurrentPortOptions) -> Result<u16> {
    let pid_file_path = opts.pid_file_path.clone();
    let ensure = opts.to_ensure_options();
    let stream = ensure_daemon_running(ensure)
        .await
        .context("ensuring unified daemon is running")?;
    drop(stream);
    read_rest_port(&pid_file_path)
}

/// Test-only entry: replaces the fork+exec spawn step with an
/// in-process closure (matching the pattern in
/// [`crate::client::ensure_daemon_running_for_tests`]). The closure is
/// only invoked when no usable daemon is found; warm calls skip it and
/// just re-read the PID file.
#[doc(hidden)]
pub async fn current_port_with_options_for_tests<F, Fut>(
    opts: CurrentPortOptions,
    inproc_daemon: F,
) -> Result<u16>
where
    F: FnOnce(EnsureDaemonOptions) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    let pid_file_path = opts.pid_file_path.clone();
    let ensure = opts.to_ensure_options();
    let stream = ensure_daemon_running_for_tests(ensure, inproc_daemon)
        .await
        .context("ensuring unified daemon is running (in-proc spawner)")?;
    drop(stream);
    read_rest_port(&pid_file_path)
}

fn read_rest_port(pid_file_path: &std::path::Path) -> Result<u16> {
    let pid = read_pid_file(pid_file_path)
        .with_context(|| format!("reading PID file {}", pid_file_path.display()))?;
    let rest = pid.rest.ok_or_else(|| {
        anyhow!(
            "daemon at {} did not advertise a REST endpoint; \
             ensure the daemon was started without --no-rest",
            pid_file_path.display()
        )
    })?;
    Ok(rest.port)
}
