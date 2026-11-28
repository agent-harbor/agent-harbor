// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3 daemon hot-upgrade E2E coverage.
//!
//! These tests use real `ah daemon serve` subprocesses and real
//! `ah agent record --passthrough --headless` runner subprocesses. The
//! session payload is a deterministic shell program so the LLM boundary is not
//! involved in this focused runner/daemon handoff scenario.

#![cfg(unix)]

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::net::TcpListener;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_activation_store::{ActivationStore, LiveReference, VersionId};
use ah_cli::daemon::{DaemonPidFile, read_pid_file};
use ah_core::task_manager_wire::{
    RUNNER_PROTOCOL_VERSION_CURRENT, RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED, TaskManagerMessage,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;

#[cfg(target_os = "macos")]
#[path = "common/in_place_handover.rs"]
mod in_place_handover;

const PORTABLE_UNIX_SOCKET_PATH_LIMIT: usize = 100;

/// How long a daemon start or an in-place exec may take on a loaded macOS host
/// before a test of the in-place hand-over gives up: a daemon start there can
/// take two minutes (issue
/// `2026-11-23-daemon-startup-takes-minutes-on-a-loaded-macos-host-and-daemon-tests-time-out`).
/// Only a bound: every wait ends as soon as what it waits for holds.
#[cfg(target_os = "macos")]
const IN_PLACE_BOUND: Duration = Duration::from_secs(300);

#[derive(Clone)]
struct M3Env {
    root: PathBuf,
    ah_home: PathBuf,
    runtime_dir: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    acp_sock: PathBuf,
    recordings_dir: PathBuf,
    daemon_db_path: PathBuf,
    evidence_dir: PathBuf,
    activation_store: PathBuf,
    ah_bin: PathBuf,
    /// The app bundle's daemon binary of the in-place hand-over tests
    /// (`common/in_place_handover.rs`); installed only by [`Self::new_in_place`].
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    bundle_bin: PathBuf,
    /// This test's own log.
    log_path: PathBuf,
    /// Keep every `ah` process away from the host's home, configuration,
    /// cache and log (set by [`Self::new_in_place`]).
    isolated: bool,
}

impl M3Env {
    fn new(test_name: &str) -> Result<Self> {
        let temp_base = socket_safe_temp_base();
        std::fs::create_dir_all(&temp_base)
            .with_context(|| format!("creating socket-safe temp base {}", temp_base.display()))?;
        let root = temp_base.join(format!(
            "ahm3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let ah_home = root.join("ah-home");
        let runtime_dir = root.join("runtime");
        let evidence_dir = root.join("evidence");
        let recordings_dir = root.join("recordings");
        let daemon_db_path = root.join("daemon.sqlite");
        let activation_store = root.join("activation-store");
        std::fs::create_dir_all(runtime_dir.join("agentharbor"))?;
        std::fs::create_dir_all(&evidence_dir)?;
        std::fs::create_dir_all(&recordings_dir)?;
        let ah_bin = assert_cmd::cargo::cargo_bin!("ah");
        Ok(Self {
            bundle_bin: root.join("Agent Harbor.app/Contents/Resources/cli/ah"),
            log_path: root.join(format!("{test_name}.log")),
            isolated: false,
            root,
            pid_file: ah_home.join("daemon.pid"),
            control_sock: runtime_dir.join("agentharbor").join("daemon.sock"),
            task_manager_sock: runtime_dir.join("tm.sock"),
            acp_sock: runtime_dir.join("acp.sock"),
            ah_home,
            runtime_dir,
            recordings_dir,
            daemon_db_path,
            evidence_dir,
            activation_store,
            ah_bin: ah_bin.to_path_buf(),
        })
    }

    /// An environment for a test of the in-place hand-over on macOS: the
    /// daemon runs from an app bundle's daemon binary (this build's `ah`,
    /// installed and run once), and every `ah` process of the test keeps away
    /// from the host's home, configuration, cache and log.
    #[cfg(target_os = "macos")]
    fn new_in_place(test_name: &str) -> Result<Self> {
        let mut env = Self::new(test_name)?;
        env.isolated = true;
        for dir in ["home", "xdg-config", "xdg-cache"] {
            std::fs::create_dir_all(env.root.join(dir))?;
        }
        std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;
        std::fs::File::create(&env.log_path)?;
        in_place_handover::update_bundle_in_place(&env.bundle_bin);
        in_place_handover::warm(&env.bundle_bin);
        in_place_handover::warm(&env.ah_bin);
        Ok(env)
    }

    /// Append a line to this test's log.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn log(&self, line: impl AsRef<str>) {
        use std::io::Write as _;
        if let Ok(mut log) =
            std::fs::OpenOptions::new().create(true).append(true).open(&self.log_path)
        {
            let _ = writeln!(log, "{}", line.as_ref());
        }
    }

    /// Where a failure's evidence is: this test's log and its directory.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        format!(
            "log: {} ({size} bytes); evidence dir: {}",
            self.log_path.display(),
            self.evidence_dir.display()
        )
    }

    fn command(&self) -> Command {
        self.command_for(&self.ah_bin)
    }

    /// [`Self::command`] running `program` (the bundle's daemon binary, or
    /// this build's `ah`).
    fn command_for(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        if self.isolated {
            cmd.env("HOME", self.root.join("home"))
                .env("XDG_CONFIG_HOME", self.root.join("xdg-config"))
                .env("XDG_CACHE_HOME", self.root.join("xdg-cache"))
                // This test's own daemon log; the test-suite wrapper exports a
                // run-wide one.
                .env("AH_LOG_FILE", self.root.join("daemon.log"))
                .env("RUST_LOG", "info")
                // A loaded host can take minutes to start the new image; the
                // hand-over must not fall back for that (the default is the
                // daemon discovery timeout, 120 s).
                .env("AH_DAEMON_EXEC_READY_TIMEOUT_SECS", "600")
                .env_remove("TMUX")
                // The Home Manager module exports a session-wide `AH_BIN`;
                // inherited, it would be the identity every daemon publishes.
                .env_remove("AH_BIN")
                .env_remove("AH_TEST_EXEC_HANDOVER_FAULT")
                .env_remove("AH_DAEMON_UPGRADE_FAULT");
        }
        cmd.env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", &self.control_sock)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("AH_SOCKET_DIR", &self.runtime_dir)
            .env("AH_RECORDINGS_DIR", &self.recordings_dir)
            .env("AH_DAEMON_DB_PATH", &self.daemon_db_path)
            .env("AH_ACTIVATION_STORE", &self.activation_store)
            .env("AH_DAEMON_PAYLOAD_VERSION", "unset")
            // Keep the daemons away from host-wide state: the standard log
            // directory (a hot-upgrade successor writes `daemon.log` there) and
            // the host's real ZFS pool and mounts, which the resource
            // reconciler and the leak GC would otherwise inventory under the
            // default deployment id. Nothing these tests check depends on
            // either subsystem.
            .env("XDG_DATA_HOME", self.root.join("xdg-data"))
            .env("XDG_STATE_HOME", self.root.join("xdg-state"))
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_LEAK_GC_ENABLED", "0")
            // These daemons name their REST port with `--rest-port` (a
            // reserved one, or the predecessor's on a hot upgrade), which
            // `AH_REST_PORT` would outrank; the test runner exports it as 0.
            .env_remove("AH_REST_PORT")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }
}

fn socket_safe_temp_base() -> PathBuf {
    // The test suite deliberately points TMPDIR at a long per-run directory.
    // These tests bind Unix sockets below their temp root, so use a short root
    // everywhere instead of inheriting a path that can exceed SUN_LEN before
    // the product code under test starts.
    PathBuf::from("/tmp")
}

fn runner_session_sock_path(env: &M3Env, session_id: &str) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    session_id.hash(&mut hasher);
    env.root.join(format!("s{:016x}.sock", hasher.finish()))
}

fn assert_portable_unix_socket_path(path: &Path) {
    let len = path.as_os_str().as_bytes().len();
    assert!(
        len < PORTABLE_UNIX_SOCKET_PATH_LIMIT,
        "Unix socket path should stay under conservative portable limit {PORTABLE_UNIX_SOCKET_PATH_LIMIT}; got {len}: {}",
        path.display()
    );
}

#[test]
fn m3_runner_session_socket_paths_stay_portable() -> Result<()> {
    let env = M3Env::new("m3_runner_session_socket_paths_stay_portable")?;
    for session_id in [
        "m6-unsupported-old-runner",
        "m6-rollback-after-failure",
        "m3-session-with-a-long-human-readable-id",
    ] {
        assert_portable_unix_socket_path(&runner_session_sock_path(&env, session_id));
    }
    Ok(())
}

struct DaemonProc {
    child: Child,
}

impl DaemonProc {
    #[cfg(not(target_os = "macos"))]
    async fn wait_for_exit(&mut self) -> Result<()> {
        let status = tokio::time::timeout(Duration::from_secs(5), self.child.wait())
            .await
            .context("daemon did not exit after upgrade drain")??;
        if !status.success() {
            bail!("daemon exited with {status}");
        }
        Ok(())
    }

    async fn wait_for_failure(&mut self) -> Result<()> {
        let status = tokio::time::timeout(Duration::from_secs(5), self.child.wait())
            .await
            .context("fault-injected daemon did not exit")??;
        if status.success() {
            bail!("fault-injected daemon unexpectedly exited successfully");
        }
        Ok(())
    }

    async fn stop(mut self) {
        if let Some(pid) = self.child.id() {
            let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
    }
}

impl Drop for DaemonProc {
    fn drop(&mut self) {
        if let Some(pid) = self.child.id() {
            let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
    }
}

struct RunnerProc {
    session_id: String,
    manifest: PathBuf,
    session_sock: PathBuf,
    stop_file: PathBuf,
    child: Child,
    pid: u32,
}

fn request_runner_stop(stop_file: &Path) -> std::io::Result<()> {
    std::fs::write(stop_file, b"stop")
}

impl RunnerProc {
    fn request_stop(&self) -> Result<()> {
        request_runner_stop(&self.stop_file)?;
        Ok(())
    }

    async fn wait(self) -> Result<()> {
        self.wait_within(Duration::from_secs(10)).await
    }

    /// [`Self::wait`], for up to `timeout` (a loaded host's runner may take
    /// longer to flush its last events and exit).
    async fn wait_within(mut self, timeout: Duration) -> Result<()> {
        let status = tokio::time::timeout(timeout, self.child.wait())
            .await
            .context("runner did not exit after stop file")??;
        if !status.success() {
            bail!("runner {} exited with {status}", self.session_id);
        }
        Ok(())
    }

    async fn stop(self) -> Result<()> {
        self.request_stop()?;
        self.wait().await
    }

    /// [`Self::stop`], waiting up to `timeout` for the exit.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    async fn stop_within(self, timeout: Duration) -> Result<()> {
        self.request_stop()?;
        self.wait_within(timeout).await
    }
}

impl Drop for RunnerProc {
    fn drop(&mut self) {
        let _ = request_runner_stop(&self.stop_file);
        if let Some(pid) = self.child.id() {
            let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
    }
}

#[derive(Default)]
struct ScenarioEvidence {
    processes: Value,
    versions: Value,
    cursors_events: Value,
    followers: Value,
    assertions: Value,
}

fn is_pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

fn unix_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn reserve_rest_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("reserving REST test port")?;
    Ok(listener.local_addr()?.port())
}

async fn wait_for_pid(
    env: &M3Env,
    expected_version: &str,
    old_pid: Option<u32>,
) -> Result<DaemonPidFile> {
    wait_for_pid_file_within(
        env,
        Duration::from_secs(15),
        &format!("version {expected_version}"),
        |pid| pid.version == expected_version && old_pid.is_none_or(|old| pid.pid != old),
    )
    .await
}

/// Wait up to `timeout` for a PID file that `accept` takes and that names all
/// of this environment's endpoints (task-manager socket, REST, ACP socket).
async fn wait_for_pid_file_within(
    env: &M3Env,
    timeout: Duration,
    what: &str,
    accept: impl Fn(&DaemonPidFile) -> bool,
) -> Result<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    let mut last_raw = None;
    loop {
        if let Ok(raw) = std::fs::read_to_string(&env.pid_file) {
            last_raw = Some(raw.clone());
            if let Ok(pid) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if accept(&pid)
                    && pid.task_manager_sock.as_ref() == Some(&env.task_manager_sock)
                    && pid.rest.is_some()
                    && pid.acp_sock.as_ref() == Some(&env.acp_sock)
                {
                    return Ok(pid);
                }
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out after {timeout:?} waiting for daemon pid file {} with {what}; last raw pid file: {:?}; evidence: {}",
                env.pid_file.display(),
                last_raw,
                env.evidence_dir.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_events(
    env: &M3Env,
    session_id: &str,
    expected: usize,
) -> Result<Vec<SessionEvent>> {
    wait_for_events_within(env, session_id, expected, Duration::from_secs(15)).await
}

async fn wait_for_events_within(
    env: &M3Env,
    session_id: &str,
    expected: usize,
    timeout: Duration,
) -> Result<Vec<SessionEvent>> {
    let path = events_ahr_path(&env.recordings_dir, session_id);
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(events) = reconstruct_session_events(&path) {
            if status_events(&events).len() >= expected {
                return Ok(events);
            }
        }
        if Instant::now() >= deadline {
            let count = reconstruct_session_events(&path)
                .map(|events| status_events(&events).len())
                .unwrap_or(0);
            bail!(
                "timed out waiting for {expected} events for {session_id} at {}; got {count}",
                path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn assert_no_events_for(env: &M3Env, session_id: &str, duration: Duration) -> Result<()> {
    let path = events_ahr_path(&env.recordings_dir, session_id);
    let deadline = Instant::now() + duration;
    loop {
        if let Ok(events) = reconstruct_session_events(&path) {
            if !events.is_empty() {
                bail!(
                    "session {session_id} unexpectedly persisted {} event(s) at {}; evidence: {}",
                    events.len(),
                    path.display(),
                    env.evidence_dir.display()
                );
            }
        }
        if Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_path(path: &Path) -> Result<()> {
    wait_for_path_within(path, Duration::from_secs(10)).await
}

async fn wait_for_path_within(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    bail!("timed out waiting for path {}", path.display())
}

async fn wait_for_manifest(path: &Path) -> Result<Value> {
    wait_for_manifest_within(path, Duration::from_secs(10)).await
}

async fn wait_for_manifest_within(path: &Path, timeout: Duration) -> Result<Value> {
    wait_for_path_within(path, timeout).await?;
    let raw = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

fn spawn_daemon(
    env: &M3Env,
    version: &str,
    upgrade_from: Option<&Path>,
    rest_port: Option<u16>,
    remote_server: Option<&str>,
) -> Result<DaemonProc> {
    spawn_daemon_with_fault(env, version, upgrade_from, rest_port, remote_server, None)
}

fn spawn_daemon_with_fault(
    env: &M3Env,
    version: &str,
    upgrade_from: Option<&Path>,
    rest_port: Option<u16>,
    remote_server: Option<&str>,
    upgrade_fault: Option<&str>,
) -> Result<DaemonProc> {
    let mut cmd = daemon_command(env, &env.ah_bin, version, rest_port, remote_server);
    if let Some(upgrade_fault) = upgrade_fault {
        cmd.env("AH_DAEMON_UPGRADE_FAULT", upgrade_fault);
    }
    if let Some(path) = upgrade_from {
        cmd.env("AH_DAEMON_UPGRADE_REBIND_DELAY_MS", "750");
        cmd.arg("--upgrade-from").arg(path);
    }
    spawn_daemon_command(env, cmd, version)
}

/// `ah server start` of this environment's daemon, running `program`, stamped
/// `version`.
fn daemon_command(
    env: &M3Env,
    program: &Path,
    version: &str,
    rest_port: Option<u16>,
    remote_server: Option<&str>,
) -> Command {
    let mut cmd = env.command_for(program);
    cmd.env("AH_DAEMON_PAYLOAD_VERSION", version)
        .args([
            "server",
            "start",
            "--no-access-point-loop",
            "--daemon-child",
            "--idle-timeout",
            "120",
            "--pid-file",
        ])
        .arg(&env.pid_file)
        .arg("--control-sock")
        .arg(&env.control_sock)
        .arg("--task-manager-sock")
        .arg(&env.task_manager_sock)
        .arg("--recordings-dir")
        .arg(&env.recordings_dir)
        .arg("--acp-sock")
        .arg(&env.acp_sock)
        .arg("--rest-port")
        .arg(rest_port.unwrap_or(0).to_string());
    if let Some(remote_server) = remote_server {
        cmd.arg("--remote-server").arg(remote_server);
    }
    cmd
}

/// Spawn `cmd`, a [`daemon_command`], logging to the evidence directory.
fn spawn_daemon_command(env: &M3Env, mut cmd: Command, version: &str) -> Result<DaemonProc> {
    // A payload identity may name an executable path (`…|bin:/…`).
    let log_stem = format!("daemon-{}", version.replace(['/', '|', ':'], "_"));
    cmd.stdout(std::fs::File::create(
        env.evidence_dir.join(format!("{log_stem}.stdout.log")),
    )?);
    cmd.stderr(std::fs::File::create(
        env.evidence_dir.join(format!("{log_stem}.stderr.log")),
    )?);
    let child = cmd.spawn().context("spawning ah daemon serve")?;
    let _pid = child.id().context("daemon child has no pid")?;
    Ok(DaemonProc { child })
}

fn spawn_runner(env: &M3Env, session_id: &str, version: &str) -> Result<RunnerProc> {
    spawn_runner_with_options(env, session_id, version, None, None)
}

fn spawn_runner_with_options(
    env: &M3Env,
    session_id: &str,
    version: &str,
    runner_protocol_version: Option<u16>,
    payload_root: Option<&Path>,
) -> Result<RunnerProc> {
    let session_sock = runner_session_sock_path(env, session_id);
    assert_portable_unix_socket_path(&session_sock);
    let manifest = env.evidence_dir.join(format!("{session_id}.runner.json"));
    let stop_file = env.root.join(format!("{session_id}.stop"));
    let script = format!(
        "printf '{session_id}:pre\\n'; \
         while [ ! -f '{}' ]; do printf '{session_id}:tick\\n'; sleep 0.2; done; \
         printf '{session_id}:post\\n'",
        stop_file.display()
    );

    let mut cmd = env.command();
    let payload_root =
        payload_root.map(Path::to_path_buf).unwrap_or_else(|| env.root.join(version));
    cmd.env("AH_DAEMON_PAYLOAD_VERSION", version)
        .env("AH_RUNNER_VERSION", version)
        .env("AH_RUNNER_PAYLOAD_ROOT", payload_root)
        .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
        .args([
            "agent",
            "record",
            "--headless",
            "--passthrough",
            "--session-id",
            session_id,
            "--task-manager-socket",
        ])
        .arg(&env.task_manager_sock)
        .arg("--session-socket")
        .arg(&session_sock)
        .arg("--runner-manifest")
        .arg(&manifest)
        .arg("--")
        .args(["bash", "-lc", &script]);
    if let Some(version) = runner_protocol_version {
        cmd.env("AH_RUNNER_PROTOCOL_VERSION", version.to_string());
    }
    cmd.stdout(std::fs::File::create(
        env.evidence_dir.join(format!("{session_id}.stdout.log")),
    )?);
    cmd.stderr(std::fs::File::create(
        env.evidence_dir.join(format!("{session_id}.stderr.log")),
    )?);
    let child = cmd.spawn().context("spawning ah agent record")?;
    let pid = child.id().context("runner child has no pid")?;
    Ok(RunnerProc {
        session_id: session_id.to_string(),
        manifest,
        session_sock,
        stop_file,
        child,
        pid,
    })
}

struct FollowerProbe {
    transcript: Arc<AsyncMutex<String>>,
    notify: Arc<Notify>,
    handle: JoinHandle<Result<String>>,
}

impl FollowerProbe {
    async fn connect(path: &Path) -> Result<Self> {
        Self::connect_for(path, Duration::from_secs(30)).await
    }

    /// [`Self::connect`], reading until the session's exit for up to
    /// `open_for` (a scenario on a loaded host keeps a follower open across
    /// daemon starts that take minutes).
    async fn connect_for(path: &Path, open_for: Duration) -> Result<Self> {
        wait_for_path(path).await?;
        let stream = tokio::net::UnixStream::connect(path).await?;
        let transcript = Arc::new(AsyncMutex::new(String::new()));
        let notify = Arc::new(Notify::new());
        let handle = tokio::spawn(read_follower_to_exit(
            stream,
            transcript.clone(),
            notify.clone(),
            open_for,
        ));
        Ok(Self {
            transcript,
            notify,
            handle,
        })
    }

    async fn wait_contains(&self, needle: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            {
                let transcript = self.transcript.lock().await;
                if transcript.contains(needle) {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                let transcript = self.transcript.lock().await.clone();
                bail!(
                    "timed out waiting for open follower transcript to contain {needle:?}; got {transcript:?}"
                );
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = tokio::time::timeout(remaining, self.notify.notified()).await;
        }
    }

    #[cfg(not(target_os = "macos"))]
    async fn transcript_len(&self) -> usize {
        self.transcript.lock().await.len()
    }

    #[cfg(not(target_os = "macos"))]
    async fn wait_transcript_len_greater_than(
        &self,
        previous_len: usize,
        label: &str,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            {
                let transcript = self.transcript.lock().await;
                if transcript.len() > previous_len {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                let transcript = self.transcript.lock().await.clone();
                bail!(
                    "timed out waiting for follower transcript to advance after {label}; previous_len={previous_len}; transcript: {transcript:?}"
                );
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = tokio::time::timeout(remaining, self.notify.notified()).await;
        }
    }

    async fn finish(self) -> Result<String> {
        self.handle.await.context("follower reader task panicked")?
    }
}

async fn read_follower_to_exit(
    mut stream: tokio::net::UnixStream,
    transcript: Arc<AsyncMutex<String>>,
    notify: Arc<Notify>,
    open_for: Duration,
) -> Result<String> {
    let deadline = Instant::now() + open_for;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let transcript = transcript.lock().await.clone();
            bail!("timed out waiting for follower PtyExit; transcript: {transcript:?}");
        }
        match tokio::time::timeout(remaining, TaskManagerMessage::read_from(&mut stream)).await {
            Ok(Ok(TaskManagerMessage::PtyData(bytes))) => {
                let mut guard = transcript.lock().await;
                guard.push_str(&String::from_utf8_lossy(&bytes));
                notify.notify_waiters();
            }
            Ok(Ok(TaskManagerMessage::PtyExit(_))) => {
                let guard = transcript.lock().await;
                return Ok(guard.clone());
            }
            Ok(Ok(_)) => {}
            Ok(Err(err)) => return Err(err).context("reading follower session socket"),
            Err(_) => {
                let transcript = transcript.lock().await.clone();
                bail!("timed out waiting for follower frame; transcript: {transcript:?}");
            }
        }
    }
}

async fn fetch_sse_history(
    rest: &ah_cli::daemon::RestEndpoint,
    session_id: &str,
    after: usize,
    expected_min: usize,
) -> Result<Vec<(usize, Value)>> {
    let url = format!(
        "http://{}:{}/api/v1/sessions/{}/events?after={}",
        rest.host, rest.port, session_id, after
    );
    let mut response = reqwest::get(&url).await?.error_for_status()?;
    let mut body = String::new();
    let mut events = Vec::new();

    loop {
        let idle_timeout = if events.len() >= expected_min {
            Duration::from_millis(750)
        } else {
            Duration::from_secs(10)
        };
        match tokio::time::timeout(idle_timeout, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                body.push_str(&String::from_utf8_lossy(&chunk));
                drain_sse_frames(&mut body, &mut events)?;
            }
            Ok(Ok(None)) => {
                drain_sse_frames(&mut body, &mut events)?;
                break;
            }
            Ok(Err(err)) => return Err(err).context("reading SSE session event chunk"),
            Err(_) if events.len() >= expected_min => break,
            Err(_) => {
                bail!(
                    "timed out waiting for at least {expected_min} SSE event(s) from {url}; got ids {:?}; partial body: {:?}",
                    events.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                    body
                );
            }
        }
    }

    Ok(events)
}

fn drain_sse_frames(buffer: &mut String, events: &mut Vec<(usize, Value)>) -> Result<()> {
    while let Some(end) = buffer.find("\n\n") {
        let frame = buffer[..end].to_string();
        buffer.drain(..end + 2);
        if let Some(event) = parse_sse_frame(&frame)? {
            events.push(event);
        }
    }
    Ok(())
}

fn parse_sse_frame(frame: &str) -> Result<Option<(usize, Value)>> {
    let mut id = None;
    let mut data = None;
    for line in frame.lines() {
        if let Some(raw) = line.strip_prefix("id:") {
            id = Some(raw.trim().parse::<usize>()?);
        } else if let Some(raw) = line.strip_prefix("data:") {
            data = Some(serde_json::from_str(raw.trim())?);
        }
    }
    let Some(data) = data else {
        return Ok(None);
    };
    let id = id.with_context(|| format!("SSE frame missing id: {frame}"))?;
    Ok(Some((id, data)))
}

async fn acp_connectable(path: &Path) -> bool {
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::UnixStream::connect(path),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

async fn acp_load_statuses(
    path: &Path,
    session_id: &str,
    after: usize,
    expected: &[&str],
    reject_extra_status: bool,
) -> Result<Vec<String>> {
    wait_for_path(path).await?;
    let stream = tokio::net::UnixStream::connect(path)
        .await
        .with_context(|| format!("connecting ACP socket {}", path.display()))?;
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "1.0"}
    });
    let load = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/load",
        "params": {"sessionId": session_id, "after": after}
    });
    writer.write_all(serde_json::to_string(&initialize)?.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.write_all(serde_json::to_string(&load)?.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await?;

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_initialize = false;
    let mut saw_load = false;
    let mut statuses = Vec::new();
    let mut raw_lines = Vec::new();

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Some(line) = tokio::time::timeout(remaining, lines.next_line())
            .await
            .context("timed out reading ACP JSON-RPC response")??
        else {
            break;
        };
        raw_lines.push(line.clone());
        let value: Value = serde_json::from_str(&line)
            .with_context(|| format!("parsing ACP JSON-RPC line: {line}"))?;
        match value.get("id").and_then(Value::as_i64) {
            Some(1) => {
                assert_eq!(
                    value["result"]["capabilities"]["loadSession"], true,
                    "ACP initialize must advertise loadSession"
                );
                saw_initialize = true;
            }
            Some(2) => {
                if value.get("error").is_some() {
                    bail!("ACP session/load returned error: {value}");
                }
                assert_eq!(
                    value["result"]["sessionId"], session_id,
                    "ACP session/load must return the requested runner-backed session id"
                );
                saw_load = true;
            }
            _ => {}
        }

        if value.get("method").and_then(Value::as_str) == Some("session/update") {
            let params = value.get("params").cloned().unwrap_or(Value::Null);
            let update_session = params
                .get("sessionId")
                .or_else(|| params.get("session_id"))
                .and_then(Value::as_str);
            if update_session == Some(session_id) {
                let event = params.get("event").or_else(|| params.get("meta"));
                if let Some(event) = event {
                    if event.get("type").and_then(Value::as_str) == Some("status") {
                        if let Some(status) = event.get("status").and_then(Value::as_str) {
                            statuses.push(status.to_string());
                        }
                    }
                }
            }
        }

        if saw_initialize && saw_load && statuses.len() >= expected.len() {
            break;
        }
    }

    if !saw_initialize || !saw_load || statuses.len() < expected.len() {
        bail!(
            "ACP JSON-RPC session/load did not reach expected state for {session_id} after cursor {after}; init={saw_initialize}, load={saw_load}, statuses={statuses:?}, raw={raw_lines:?}"
        );
    }

    let expected_statuses: Vec<String> = expected.iter().map(|status| status.to_string()).collect();
    assert_eq!(
        statuses, expected_statuses,
        "ACP status replay from cursor {after} must be exact"
    );

    if reject_extra_status {
        match tokio::time::timeout(Duration::from_millis(300), lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                let value: Value = serde_json::from_str(&line)
                    .with_context(|| format!("parsing extra ACP JSON-RPC line: {line}"))?;
                if value.get("method").and_then(Value::as_str) == Some("session/update") {
                    let params = value.get("params").cloned().unwrap_or(Value::Null);
                    let event = params.get("event").or_else(|| params.get("meta"));
                    if event.and_then(|event| event.get("type")).and_then(Value::as_str)
                        == Some("status")
                    {
                        bail!(
                            "ACP replay from cursor {after} emitted an extra status update after {statuses:?}: {value}"
                        );
                    }
                }
            }
            Ok(Ok(None)) | Err(_) => {}
            Ok(Err(err)) => return Err(err).context("reading extra ACP line"),
        }
    }

    Ok(statuses)
}

/// Whether `event` is the monitoring capability profile a recorder records
/// at the start of every session (an `Orchestration` event of kind
/// `monitoring_capabilities`, `ah_rest_api_contract::llm_traffic_sources`).
/// The M3 runner streams were written before recorders sent it; it is the one
/// non-status event they may carry.
fn is_monitoring_profile(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::Orchestration(orchestration)
        if orchestration.kind
            == ah_rest_api_contract::llm_traffic_sources::KIND_MONITORING_CAPABILITIES.as_bytes())
}

/// The status events of an M3 runner stream; any other event than a status or
/// the monitoring capability profile fails the test.
fn status_events(events: &[SessionEvent]) -> Vec<SessionStatus> {
    events
        .iter()
        .filter(|event| !is_monitoring_profile(event))
        .map(|event| match event {
            SessionEvent::Status(status) => status.status.clone(),
            other => panic!("unexpected non-status event in M3 runner stream: {other:?}"),
        })
        .collect()
}

fn assert_contiguous_events(events: &[SessionEvent], expected_len: usize) {
    let statuses = status_events(events);
    assert_eq!(
        statuses.len(),
        expected_len,
        "status event count must be exact; events: {events:?}"
    );
    assert_eq!(statuses.first(), Some(&SessionStatus::Running));
    if expected_len > 1 {
        assert_eq!(statuses.last(), Some(&SessionStatus::Completed));
    }
}

fn assert_transcript_markers(session_id: &str, transcript: &str) {
    let pre = format!("{session_id}:pre");
    let tick = format!("{session_id}:tick");
    let post = format!("{session_id}:post");
    let lines: Vec<_> = transcript.lines().map(|line| line.trim_end_matches('\r')).collect();
    let pre_idx = lines
        .iter()
        .position(|line| *line == pre)
        .unwrap_or_else(|| panic!("transcript missing exact pre marker {pre:?}: {transcript:?}"));
    let tick_idx = lines
        .iter()
        .enumerate()
        .skip(pre_idx + 1)
        .find_map(|(idx, line)| (*line == tick).then_some(idx))
        .unwrap_or_else(|| {
            panic!("transcript missing exact tick marker after pre {tick:?}: {transcript:?}")
        });
    let post_idx = lines
        .iter()
        .enumerate()
        .skip(tick_idx + 1)
        .find_map(|(idx, line)| (*line == post).then_some(idx))
        .unwrap_or_else(|| {
            panic!("transcript missing exact post marker after tick {post:?}: {transcript:?}")
        });
    assert!(
        pre_idx < tick_idx && tick_idx < post_idx,
        "transcript markers must be ordered pre < tick < post; got pre={pre_idx}, tick={tick_idx}, post={post_idx}, transcript={transcript:?}"
    );
}

#[tokio::test]
async fn runner_proc_drop_requests_stop_file_for_early_failure_cleanup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let stop_file = tmp.path().join("runner.stop");
    let mut child = Command::new("sleep");
    child.arg("60").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let child = child.spawn().context("spawn dummy runner child")?;
    let pid = child.id().context("dummy runner child has no pid")?;

    let runner = RunnerProc {
        session_id: "drop-cleanup-test".to_string(),
        manifest: tmp.path().join("runner.json"),
        session_sock: tmp.path().join("runner.sock"),
        stop_file: stop_file.clone(),
        child,
        pid,
    };
    drop(runner);

    assert!(
        stop_file.exists(),
        "dropping a runner must create its stop file so shell payloads can exit during early test failures"
    );
    Ok(())
}

fn stage_activation_payload(store: &ActivationStore, version: &VersionId) -> Result<PathBuf> {
    let staged = store.stage_version(version.clone())?;
    std::fs::create_dir_all(staged.path().join("bin"))?;
    std::fs::create_dir_all(staged.path().join("share/agent-harbor/ah-lib"))?;
    std::fs::write(
        staged.path().join("bin/ah"),
        format!("activation payload {version}\n"),
    )?;
    std::fs::write(
        staged.path().join("share/agent-harbor/ah-lib/version"),
        format!("{version}\n"),
    )?;
    Ok(staged.commit()?)
}

#[cfg(not(target_os = "macos"))]
fn stage_activation_payload_with_daemon(
    store: &ActivationStore,
    version: &VersionId,
    daemon_bin: &Path,
) -> Result<PathBuf> {
    let staged = store.stage_version(version.clone())?;
    std::fs::create_dir_all(staged.path().join("bin"))?;
    std::fs::create_dir_all(staged.path().join("share/agent-harbor/ah-lib"))?;
    std::os::unix::fs::symlink(daemon_bin, staged.path().join("bin/ah"))?;
    std::fs::write(
        staged.path().join("share/agent-harbor/ah-lib/version"),
        format!("{version}\n"),
    )?;
    Ok(staged.commit()?)
}

fn write_runner_live_reference(
    store: &ActivationStore,
    runner: &RunnerProc,
    version: &VersionId,
    payload_root: &Path,
    runner_protocol_version: u16,
) -> Result<()> {
    let mut reference = LiveReference::activation_runner(
        format!("runner-{}", runner.session_id),
        runner.pid,
        version.clone(),
        payload_root,
    );
    reference.metadata.insert("session_id".to_string(), runner.session_id.clone());
    reference.metadata.insert(
        "runner_protocol_version".to_string(),
        runner_protocol_version.to_string(),
    );
    store.write_live_reference(&reference)?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn run_public_activation_with_fault(
    env: &M3Env,
    installed_version_dir: &Path,
    version: &VersionId,
    fault: &str,
    label: &str,
) -> Result<std::process::Output> {
    run_public_activation_with_fault_env(
        env,
        installed_version_dir,
        version,
        "AH_DAEMON_UPGRADE_FAULT",
        fault,
        label,
    )
    .await
}

#[cfg(not(target_os = "macos"))]
async fn run_public_activation_with_fault_env(
    env: &M3Env,
    installed_version_dir: &Path,
    version: &VersionId,
    fault_env: &str,
    fault: &str,
    label: &str,
) -> Result<std::process::Output> {
    let mut cmd = env.command();
    cmd.env(fault_env, fault)
        .args([
            "server",
            "activate-installed-version",
            "--storage-mode",
            "managed",
            "--version-id",
            version.as_str(),
            "--runtime-channel",
            "native-linux",
        ])
        .arg("--installed-version-dir")
        .arg(installed_version_dir)
        .arg("--activation-store")
        .arg(&env.activation_store)
        .arg("--pid-file")
        .arg(&env.pid_file)
        .arg("--control-sock")
        .arg(&env.control_sock)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = cmd.output().await.context("running public activation command")?;
    std::fs::write(
        env.evidence_dir.join(format!("{label}.stdout.log")),
        &output.stdout,
    )?;
    std::fs::write(
        env.evidence_dir.join(format!("{label}.stderr.log")),
        &output.stderr,
    )?;
    Ok(output)
}

#[cfg(not(target_os = "macos"))]
async fn run_m3_scenario(test_name: &str) -> Result<ScenarioEvidence> {
    let env = M3Env::new(test_name)?;
    std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;
    std::fs::create_dir_all(env.root.join("N"))?;
    std::fs::create_dir_all(env.root.join("N+1"))?;
    let rest_port = reserve_rest_port()?;
    let rest_bridge_url = format!("http://127.0.0.1:{rest_port}");

    let mut daemon_n = spawn_daemon(&env, "N", None, Some(rest_port), Some(&rest_bridge_url))?;
    let pid_n = wait_for_pid(&env, "N", None).await?;
    let rest_n = pid_n.rest.clone().context("daemon N rest endpoint")?;

    let runner_a = spawn_runner(&env, "m3-session-a", "N")?;
    let runner_b = spawn_runner(&env, "m3-session-b", "N")?;
    let runner_c = spawn_runner(&env, "m3-session-c", "N")?;
    let old_runner_pids = BTreeMap::from([
        (runner_a.session_id.clone(), runner_a.pid),
        (runner_b.session_id.clone(), runner_b.pid),
        (runner_c.session_id.clone(), runner_c.pid),
    ]);
    let manifest_a = wait_for_manifest(&runner_a.manifest).await?;
    let manifest_b = wait_for_manifest(&runner_b.manifest).await?;
    let manifest_c = wait_for_manifest(&runner_c.manifest).await?;
    wait_for_path(&runner_a.session_sock).await?;
    wait_for_path(&runner_b.session_sock).await?;
    wait_for_path(&runner_c.session_sock).await?;

    let pre_upgrade_follower = FollowerProbe::connect(&runner_a.session_sock).await?;
    pre_upgrade_follower.wait_contains("m3-session-a:pre").await?;
    pre_upgrade_follower.wait_contains("m3-session-a:tick").await?;

    for session in old_runner_pids.keys() {
        let events = wait_for_events(&env, session, 1).await?;
        assert_contiguous_events(&events, 1);
    }
    let sse_before = fetch_sse_history(&rest_n, "m3-session-a", 0, 1).await?;
    assert_eq!(
        sse_before.len(),
        1,
        "pre-upgrade SSE cursor should expose one event"
    );
    assert_eq!(
        sse_before[0].0, 1,
        "pre-upgrade SSE cursor id must be exact"
    );
    let acp_before_statuses =
        acp_load_statuses(&env.acp_sock, "m3-session-a", 0, &["running"], false).await?;
    let acp_before = acp_connectable(&env.acp_sock).await;
    assert!(
        acp_before,
        "ACP socket must remain connectable before upgrade after JSON-RPC load"
    );

    let upgrade_spawned_at_unix_ms = unix_ms();
    let daemon_np1 = spawn_daemon(
        &env,
        "N+1",
        Some(&env.pid_file),
        pid_n.rest.as_ref().map(|rest| rest.port),
        Some(&rest_bridge_url),
    )?;
    let upgrade_window_stop_requested_at_unix_ms = unix_ms();
    runner_b.request_stop()?;
    runner_b.wait().await?;
    let pid_np1 = wait_for_pid(&env, "N+1", Some(pid_n.pid)).await?;
    let pid_np1_observed_at_unix_ms = unix_ms();
    assert!(
        upgrade_window_stop_requested_at_unix_ms < pid_np1_observed_at_unix_ms,
        "upgrade-window runner stop must be requested before the test observes the new daemon pid file"
    );
    daemon_n.wait_for_exit().await?;
    assert!(!is_pid_alive(pid_n.pid), "old daemon pid must be reaped");
    drop(daemon_n);

    let surviving_old_runner_pids = BTreeMap::from([
        (runner_a.session_id.clone(), runner_a.pid),
        (runner_c.session_id.clone(), runner_c.pid),
    ]);
    for (session, pid) in &surviving_old_runner_pids {
        assert!(
            is_pid_alive(*pid),
            "old runner {session} pid {pid} must survive daemon upgrade"
        );
    }
    for manifest in [&manifest_a, &manifest_b, &manifest_c] {
        assert_eq!(manifest["payload_version"], "N");
    }

    let post_upgrade_follower = FollowerProbe::connect(&runner_a.session_sock).await?;
    post_upgrade_follower.wait_contains("m3-session-a:pre").await?;
    post_upgrade_follower.wait_contains("m3-session-a:tick").await?;

    let runner_new = spawn_runner(&env, "m3-session-new", "N+1")?;
    let manifest_new = wait_for_manifest(&runner_new.manifest).await?;
    assert_eq!(manifest_new["payload_version"], "N+1");
    assert!(
        is_pid_alive(runner_new.pid),
        "post-upgrade runner pid must be alive"
    );

    let runner_a_pid = runner_a.pid;
    runner_a.stop().await?;
    runner_c.stop().await?;
    runner_new.stop().await?;

    let pre_upgrade_follower_transcript = pre_upgrade_follower.finish().await?;
    let post_upgrade_follower_transcript = post_upgrade_follower.finish().await?;
    assert_transcript_markers("m3-session-a", &pre_upgrade_follower_transcript);
    assert_transcript_markers("m3-session-a", &post_upgrade_follower_transcript);

    let mut event_counts = BTreeMap::new();
    for session in [
        "m3-session-a",
        "m3-session-b",
        "m3-session-c",
        "m3-session-new",
    ] {
        let events = wait_for_events(&env, session, 2).await?;
        assert_contiguous_events(&events, 2);
        event_counts.insert(session.to_string(), events.len());
    }

    let rest_np1 = pid_np1.rest.clone().context("daemon N+1 rest endpoint")?;
    let sse_after = fetch_sse_history(&rest_np1, "m3-session-a", 1, 1).await?;
    assert_eq!(
        sse_after.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![2],
        "SSE reconnect from cursor 1 must return only event id 2"
    );
    let sse_window_full = fetch_sse_history(&rest_np1, "m3-session-b", 0, 2).await?;
    let sse_window_after_running = fetch_sse_history(&rest_np1, "m3-session-b", 1, 1).await?;
    let sse_window_after_completed = fetch_sse_history(&rest_np1, "m3-session-b", 2, 0).await?;
    assert_eq!(
        sse_window_full.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![1, 2],
        "upgrade-window runner stream must be exactly ids 1 and 2"
    );
    assert_eq!(
        sse_window_after_running.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![2],
        "upgrade-window runner reconnect from cursor 1 must return only id 2"
    );
    assert!(
        sse_window_after_completed.is_empty(),
        "upgrade-window runner reconnect from terminal cursor must return no duplicates"
    );

    let acp_after = acp_connectable(&env.acp_sock).await;
    let acp_after_statuses =
        acp_load_statuses(&env.acp_sock, "m3-session-a", 1, &["completed"], true).await?;
    assert!(
        acp_before && acp_after,
        "ACP socket must be connectable before and after daemon SIGTERM/rebind upgrade"
    );

    let old_versions: BTreeSet<_> = [&manifest_a, &manifest_b, &manifest_c]
        .into_iter()
        .map(|manifest| manifest["payload_version"].as_str().unwrap_or_default().to_string())
        .collect();

    let evidence = ScenarioEvidence {
        processes: json!({
            "daemon_old": {"pid": pid_n.pid, "version": pid_n.version},
            "daemon_new": {"pid": pid_np1.pid, "version": pid_np1.version},
            "old_runners": old_runner_pids,
            "surviving_old_runners": surviving_old_runner_pids,
            "upgrade_window_terminal_runner": {"session_id": "m3-session-b", "pid": manifest_b["pid"]},
            "new_runner": {"session_id": "m3-session-new", "pid": manifest_new["pid"]},
            "runner_a_pid_after_stop": runner_a_pid
        }),
        versions: json!({
            "old_runner_versions": old_versions,
            "new_runner_version": manifest_new["payload_version"],
            "daemon_versions": [pid_n.version, pid_np1.version],
        }),
        cursors_events: json!({
            "event_counts": event_counts,
            "sse_before_ids": sse_before.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "sse_after_ids": sse_after.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "upgrade_window_runner_full_ids": sse_window_full.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "upgrade_window_runner_after_running_ids": sse_window_after_running.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "upgrade_window_runner_after_completed_ids": sse_window_after_completed.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            "upgrade_spawned_at_unix_ms": upgrade_spawned_at_unix_ms,
            "upgrade_window_stop_requested_at_unix_ms": upgrade_window_stop_requested_at_unix_ms,
            "pid_np1_observed_at_unix_ms": pid_np1_observed_at_unix_ms,
            "acp_connectable_before": acp_before,
            "acp_connectable_after": acp_after,
            "acp_before_statuses": acp_before_statuses,
            "acp_after_cursor_1_statuses": acp_after_statuses,
        }),
        followers: json!({
            "pre_upgrade_open_through_stop": pre_upgrade_follower_transcript,
            "post_upgrade_open_through_stop": post_upgrade_follower_transcript,
        }),
        assertions: json!({
            "old_daemon_exited": !is_pid_alive(pid_n.pid),
            "old_runners_survived_upgrade": true,
            "new_sessions_use_new_runner_version": manifest_new["payload_version"] == "N+1",
            "sse_reconnect_exact_cursor": sse_after.len() == 1 && sse_after[0].0 == 2,
            "upgrade_window_terminal_event_exact_cursor": sse_window_full.len() == 2
                && sse_window_after_running.len() == 1
                && sse_window_after_running[0].0 == 2
                && sse_window_after_completed.is_empty(),
            "acp_json_rpc_replay_exact_cursor": acp_after_statuses == vec!["completed".to_string()],
            "follower_socket_runner_owned": true,
            "sigterm_rebind_not_listener_fd_handoff": true,
        }),
    };

    std::fs::write(
        env.evidence_dir.join("processes.json"),
        serde_json::to_vec_pretty(&evidence.processes)?,
    )?;
    std::fs::write(
        env.evidence_dir.join("versions.json"),
        serde_json::to_vec_pretty(&evidence.versions)?,
    )?;
    std::fs::write(
        env.evidence_dir.join("cursors-events.json"),
        serde_json::to_vec_pretty(&evidence.cursors_events)?,
    )?;
    std::fs::write(
        env.evidence_dir.join("follower-transcripts.json"),
        serde_json::to_vec_pretty(&evidence.followers)?,
    )?;
    std::fs::write(
        env.evidence_dir.join("assertions.json"),
        serde_json::to_vec_pretty(&evidence.assertions)?,
    )?;

    daemon_np1.stop().await;
    Ok(evidence)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_hot_upgrade_rollback_keeps_old_current_on_failed_adoption() -> Result<()> {
    let env = M3Env::new("e2e_hot_upgrade_rollback_keeps_old_current_on_failed_adoption")?;
    std::fs::write(
        env.evidence_dir.join("test-name.txt"),
        "e2e_hot_upgrade_rollback_keeps_old_current_on_failed_adoption",
    )?;

    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let version_np1 = VersionId::new("N-plus-1")?;
    let root_n = stage_activation_payload(&store, &version_n)?;
    let root_np1 = stage_activation_payload(&store, &version_np1)?;
    store.activate_version(&version_n)?;

    let rest_port = reserve_rest_port()?;
    let rest_bridge_url = format!("http://127.0.0.1:{rest_port}");
    let daemon_n = spawn_daemon(&env, "N", None, Some(rest_port), Some(&rest_bridge_url))?;
    let pid_n = wait_for_pid(&env, "N", None).await?;

    let runner_a = spawn_runner_with_options(&env, "m6-rollback-a", "N", None, Some(&root_n))?;
    let runner_b = spawn_runner_with_options(&env, "m6-rollback-b", "N", None, Some(&root_n))?;
    let manifest_a = wait_for_manifest(&runner_a.manifest).await?;
    let manifest_b = wait_for_manifest(&runner_b.manifest).await?;
    assert_eq!(
        manifest_a["payload_root"],
        root_n.to_string_lossy().as_ref()
    );
    assert_eq!(
        manifest_b["payload_root"],
        root_n.to_string_lossy().as_ref()
    );
    write_runner_live_reference(
        &store,
        &runner_a,
        &version_n,
        &root_n,
        RUNNER_PROTOCOL_VERSION_CURRENT,
    )?;
    write_runner_live_reference(
        &store,
        &runner_b,
        &version_n,
        &root_n,
        RUNNER_PROTOCOL_VERSION_CURRENT,
    )?;
    wait_for_events(&env, "m6-rollback-a", 1).await?;
    wait_for_events(&env, "m6-rollback-b", 1).await?;
    let pre_failure_follower = FollowerProbe::connect(&runner_a.session_sock).await?;
    pre_failure_follower.wait_contains("m6-rollback-a:pre").await?;
    pre_failure_follower.wait_contains("m6-rollback-a:tick").await?;

    let mut daemon_np1 = spawn_daemon_with_fault(
        &env,
        "N+1",
        Some(&env.pid_file),
        Some(rest_port),
        Some(&rest_bridge_url),
        Some("before-adoption"),
    )?;
    daemon_np1.wait_for_failure().await?;
    let fault_log = std::fs::read_to_string(env.evidence_dir.join("daemon-N+1.stderr.log"))?;
    assert!(
        fault_log.contains("pre-drain runner adoption validation"),
        "fault-injected successor did not fail inside adoption validation; stderr: {fault_log}; evidence: {}",
        env.evidence_dir.display()
    );

    let pid_after = read_pid_file(&env.pid_file)?;
    assert_eq!(
        pid_after.pid,
        pid_n.pid,
        "failed pre-commit adoption must leave daemon N as PID-file owner; evidence: {}",
        env.evidence_dir.display()
    );
    assert_eq!(pid_after.version, "N");
    assert_eq!(
        store.current_version()?.as_ref(),
        Some(&version_n),
        "failed pre-commit adoption must leave activation current on N; evidence: {}",
        env.evidence_dir.display()
    );
    assert!(
        root_np1.exists(),
        "staged N+1 payload should remain available for a later retry; evidence: {}",
        env.evidence_dir.display()
    );

    assert!(is_pid_alive(pid_n.pid), "daemon N must remain alive");
    assert!(is_pid_alive(runner_a.pid), "rollback runner A was killed");
    assert!(is_pid_alive(runner_b.pid), "rollback runner B was killed");

    let runner_after_failure =
        spawn_runner_with_options(&env, "m6-rollback-after-failure", "N", None, Some(&root_n))?;
    let manifest_after_failure = wait_for_manifest(&runner_after_failure.manifest).await?;
    assert_eq!(
        manifest_after_failure["payload_root"],
        root_n.to_string_lossy().as_ref()
    );
    let after_failure_events = wait_for_events(&env, "m6-rollback-after-failure", 1).await?;
    assert_contiguous_events(&after_failure_events, 1);

    runner_a.stop().await?;
    runner_b.stop().await?;
    runner_after_failure.stop().await?;
    let events_a = wait_for_events(&env, "m6-rollback-a", 2).await?;
    let events_b = wait_for_events(&env, "m6-rollback-b", 2).await?;
    let events_after_failure = wait_for_events(&env, "m6-rollback-after-failure", 2).await?;
    assert_contiguous_events(&events_a, 2);
    assert_contiguous_events(&events_b, 2);
    assert_contiguous_events(&events_after_failure, 2);
    let pre_failure_follower_transcript = pre_failure_follower.finish().await?;
    assert_transcript_markers("m6-rollback-a", &pre_failure_follower_transcript);

    std::fs::write(
        env.evidence_dir.join("assertions.json"),
        serde_json::to_vec_pretty(&json!({
            "fault_injected_during_pre_drain_adoption_validation": true,
            "old_daemon_pid": pid_n.pid,
            "pid_after_failure": pid_after.pid,
            "current_version_after_failure": store.current_version()?.map(|v| v.to_string()),
            "runner_a_pid_survived": manifest_a["pid"],
            "runner_b_pid_survived": manifest_b["pid"],
            "post_failure_runner_recorded_by_old_daemon": true,
            "pre_failure_follower_survived": true,
            "validated_live_runner_references": store.live_references()?.len(),
        }))?,
    )?;

    daemon_n.stop().await;
    Ok(())
}

// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_public_activate_installed_version_rollback_keeps_old_current_on_failed_adoption()
-> Result<()> {
    let env = M3Env::new(
        "e2e_public_activate_installed_version_rollback_keeps_old_current_on_failed_adoption",
    )?;
    std::fs::write(
        env.evidence_dir.join("test-name.txt"),
        "e2e_public_activate_installed_version_rollback_keeps_old_current_on_failed_adoption",
    )?;

    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let version_np1 = VersionId::new("N-plus-1-public")?;
    let root_n = stage_activation_payload(&store, &version_n)?;
    let root_np1 = stage_activation_payload_with_daemon(&store, &version_np1, &env.ah_bin)?;
    store.activate_version(&version_n)?;

    let rest_port = reserve_rest_port()?;
    let rest_bridge_url = format!("http://127.0.0.1:{rest_port}");
    let daemon_n = spawn_daemon(&env, "N", None, Some(rest_port), Some(&rest_bridge_url))?;
    let pid_n = wait_for_pid(&env, "N", None).await?;

    let runner =
        spawn_runner_with_options(&env, "m6-public-rollback-live", "N", None, Some(&root_n))?;
    let runner_pid = runner.pid;
    let manifest = wait_for_manifest(&runner.manifest).await?;
    assert_eq!(manifest["payload_root"], root_n.to_string_lossy().as_ref());
    assert_eq!(
        manifest["runtime_root_pin"]["status"], "pinned",
        "public activation rollback regression requires a real live runner reference"
    );
    write_runner_live_reference(
        &store,
        &runner,
        &version_n,
        &root_n,
        RUNNER_PROTOCOL_VERSION_CURRENT,
    )?;
    wait_for_events(&env, "m6-public-rollback-live", 1).await?;
    let pre_failure_follower = FollowerProbe::connect(&runner.session_sock).await?;
    pre_failure_follower.wait_contains("m6-public-rollback-live:pre").await?;
    pre_failure_follower.wait_contains("m6-public-rollback-live:tick").await?;

    let activation_output = run_public_activation_with_fault(
        &env,
        &root_np1,
        &version_np1,
        "before-adoption",
        "public-activation-before-adoption",
    )
    .await?;
    assert!(
        !activation_output.status.success(),
        "public activation with injected adoption failure unexpectedly succeeded; evidence: {}",
        env.evidence_dir.display()
    );
    let activation_stderr = String::from_utf8_lossy(&activation_output.stderr);
    assert!(
        activation_stderr.contains("successor daemon pid")
            && activation_stderr.contains("before taking over"),
        "public activation failure should report successor takeover failure; stderr: {activation_stderr}; evidence: {}",
        env.evidence_dir.display()
    );

    let pid_after = read_pid_file(&env.pid_file)?;
    assert_eq!(
        pid_after.pid,
        pid_n.pid,
        "failed public activation must leave daemon N as PID-file owner; evidence: {}",
        env.evidence_dir.display()
    );
    assert_eq!(pid_after.version, "N");
    assert_eq!(
        store.current_version()?.as_ref(),
        Some(&version_n),
        "failed public activation must leave activation current on N; evidence: {}",
        env.evidence_dir.display()
    );
    assert_eq!(
        store.current_root()?.as_ref(),
        Some(&root_n),
        "failed public activation must not publish the N+1 installed-version root; evidence: {}",
        env.evidence_dir.display()
    );
    assert!(
        root_np1.exists(),
        "failed public activation should leave N+1 payload available for retry; evidence: {}",
        env.evidence_dir.display()
    );
    assert!(is_pid_alive(pid_n.pid), "daemon N must remain alive");
    assert!(
        is_pid_alive(runner_pid),
        "live runner was killed by failed public activation"
    );

    let runner_after_failure = spawn_runner_with_options(
        &env,
        "m6-public-rollback-after-failure",
        "N",
        None,
        Some(&root_n),
    )?;
    let manifest_after_failure = wait_for_manifest(&runner_after_failure.manifest).await?;
    assert_eq!(
        manifest_after_failure["payload_root"],
        root_n.to_string_lossy().as_ref()
    );
    let after_failure_events = wait_for_events(&env, "m6-public-rollback-after-failure", 1).await?;
    assert_contiguous_events(&after_failure_events, 1);

    runner.stop().await?;
    runner_after_failure.stop().await?;
    let live_events = wait_for_events(&env, "m6-public-rollback-live", 2).await?;
    let after_failure_events = wait_for_events(&env, "m6-public-rollback-after-failure", 2).await?;
    assert_contiguous_events(&live_events, 2);
    assert_contiguous_events(&after_failure_events, 2);
    let pre_failure_follower_transcript = pre_failure_follower.finish().await?;
    assert_transcript_markers("m6-public-rollback-live", &pre_failure_follower_transcript);

    std::fs::write(
        env.evidence_dir.join("public-activation-assertions.json"),
        serde_json::to_vec_pretty(&json!({
            "used_public_activate_installed_version": true,
            "fault": "before-adoption",
            "activation_status": activation_output.status.code(),
            "old_daemon_pid": pid_n.pid,
            "pid_after_failure": pid_after.pid,
            "current_version_after_failure": store.current_version()?.map(|v| v.to_string()),
            "current_root_after_failure": store.current_root()?.map(|root| root.display().to_string()),
            "live_runner_pid_survived": runner_pid,
            "post_failure_runner_recorded_by_old_daemon": true,
            "pre_failure_follower_survived": true,
        }))?,
    )?;

    daemon_n.stop().await;
    Ok(())
}

// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_public_activate_installed_version_rolls_back_daemon_on_post_takeover_publication_failure()
-> Result<()> {
    let test_name = "e2e_public_activate_installed_version_rolls_back_daemon_on_post_takeover_publication_failure";
    let env = M3Env::new(test_name)?;
    std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;

    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let version_np1 = VersionId::new("N-plus-1-post-takeover")?;
    let root_n = stage_activation_payload_with_daemon(&store, &version_n, &env.ah_bin)?;
    let root_np1 = stage_activation_payload_with_daemon(&store, &version_np1, &env.ah_bin)?;
    store.activate_version(&version_n)?;

    let rest_port = reserve_rest_port()?;
    let rest_bridge_url = format!("http://127.0.0.1:{rest_port}");
    let mut daemon_n = spawn_daemon(&env, "N", None, Some(rest_port), Some(&rest_bridge_url))?;
    let pid_n = wait_for_pid(&env, "N", None).await?;

    let runner = spawn_runner_with_options(
        &env,
        "m6-public-post-takeover-live",
        "N",
        None,
        Some(&root_n),
    )?;
    let runner_pid = runner.pid;
    let manifest = wait_for_manifest(&runner.manifest).await?;
    assert_eq!(manifest["payload_root"], root_n.to_string_lossy().as_ref());
    assert_eq!(
        manifest["runtime_root_pin"]["status"], "pinned",
        "post-takeover rollback regression requires a real live runner reference"
    );
    write_runner_live_reference(
        &store,
        &runner,
        &version_n,
        &root_n,
        RUNNER_PROTOCOL_VERSION_CURRENT,
    )?;
    wait_for_events(&env, "m6-public-post-takeover-live", 1).await?;
    let pre_failure_follower = FollowerProbe::connect(&runner.session_sock).await?;
    pre_failure_follower.wait_contains("m6-public-post-takeover-live:pre").await?;
    pre_failure_follower.wait_contains("m6-public-post-takeover-live:tick").await?;
    let follower_len_before_activation = pre_failure_follower.transcript_len().await;

    let activation_output = run_public_activation_with_fault_env(
        &env,
        &root_np1,
        &version_np1,
        "AH_DAEMON_ACTIVATION_FAULT",
        "after-successor-before-publication",
        "public-activation-post-takeover-publication-fault",
    )
    .await?;
    assert!(
        !activation_output.status.success(),
        "public activation with post-takeover publication fault unexpectedly succeeded; evidence: {}",
        env.evidence_dir.display()
    );
    let activation_stderr = String::from_utf8_lossy(&activation_output.stderr);
    assert!(
        activation_stderr.contains("after successor daemon takeover")
            && activation_stderr.contains("daemon rollback succeeded"),
        "public activation failure should report post-takeover failure and rollback result; stderr: {activation_stderr}; evidence: {}",
        env.evidence_dir.display()
    );

    daemon_n.wait_for_exit().await?;
    // The restored generation is spawned by the activation like a successor,
    // so it publishes the payload identity of the executable it runs (the
    // value its clients compute), not the installed-version id "N"; which
    // generation it is shows in the activation pointer, asserted below
    // (issue 2026-11-03-first-launch-after-a-hot-upgrade-replaces-the-upgraded-daemon).
    let restored_identity = ah_cli::daemon::payload_version_for_executable(&env.ah_bin);
    let pid_after = wait_for_pid(&env, &restored_identity, Some(pid_n.pid)).await?;
    assert_ne!(
        pid_after.pid,
        pid_n.pid,
        "post-takeover rollback should restore daemon generation N with a new process; evidence: {}",
        env.evidence_dir.display()
    );
    assert_eq!(pid_after.version, restored_identity);
    assert!(
        is_pid_alive(pid_after.pid),
        "restored daemon N must be alive after rollback"
    );
    assert_eq!(
        store.current_version()?.as_ref(),
        Some(&version_n),
        "failed post-takeover activation must leave current_version on N; evidence: {}",
        env.evidence_dir.display()
    );
    assert_eq!(
        store.current_root()?.as_ref(),
        Some(&root_n),
        "failed post-takeover activation must leave current_root on root N; evidence: {}",
        env.evidence_dir.display()
    );
    assert!(
        root_np1.exists(),
        "failed post-takeover activation should leave N+1 payload available for retry; evidence: {}",
        env.evidence_dir.display()
    );
    assert!(
        is_pid_alive(runner_pid),
        "live runner was killed by post-takeover rollback"
    );
    pre_failure_follower
        .wait_transcript_len_greater_than(follower_len_before_activation, "post-takeover rollback")
        .await?;

    let runner_after_failure = spawn_runner_with_options(
        &env,
        "m6-public-post-takeover-after-failure",
        "N",
        None,
        Some(&root_n),
    )?;
    let manifest_after_failure = wait_for_manifest(&runner_after_failure.manifest).await?;
    assert_eq!(
        manifest_after_failure["payload_root"],
        root_n.to_string_lossy().as_ref()
    );
    let after_failure_events =
        wait_for_events(&env, "m6-public-post-takeover-after-failure", 1).await?;
    assert_contiguous_events(&after_failure_events, 1);

    runner.stop().await?;
    runner_after_failure.stop().await?;
    let live_events = wait_for_events(&env, "m6-public-post-takeover-live", 2).await?;
    let after_failure_events =
        wait_for_events(&env, "m6-public-post-takeover-after-failure", 2).await?;
    assert_contiguous_events(&live_events, 2);
    assert_contiguous_events(&after_failure_events, 2);
    let pre_failure_follower_transcript = pre_failure_follower.finish().await?;
    assert_transcript_markers(
        "m6-public-post-takeover-live",
        &pre_failure_follower_transcript,
    );

    std::fs::write(
        env.evidence_dir.join("public-activation-post-takeover-assertions.json"),
        serde_json::to_vec_pretty(&json!({
            "used_public_activate_installed_version": true,
            "activation_fault": "after-successor-before-publication",
            "activation_status": activation_output.status.code(),
            "old_daemon_pid": pid_n.pid,
            "restored_daemon_pid": pid_after.pid,
            "restored_daemon_version": pid_after.version,
            "current_version_after_failure": store.current_version()?.map(|v| v.to_string()),
            "current_root_after_failure": store.current_root()?.map(|root| root.display().to_string()),
            "live_runner_pid_survived": runner_pid,
            "follower_transcript_advanced_after_rollback": true,
            "post_failure_runner_recorded_by_restored_daemon": true,
            "root_n_has_daemon_symlink": root_n.join("bin/ah").exists(),
            "root_np1_has_daemon_symlink": root_np1.join("bin/ah").exists(),
        }))?,
    )?;

    let restored_daemon_pid = pid_after.pid;
    let _ = unsafe { libc::kill(restored_daemon_pid as libc::pid_t, libc::SIGTERM) };
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_hot_upgrade_old_runner_compatibility_window() -> Result<()> {
    let env = M3Env::new("e2e_hot_upgrade_old_runner_compatibility_window")?;
    std::fs::write(
        env.evidence_dir.join("test-name.txt"),
        "e2e_hot_upgrade_old_runner_compatibility_window",
    )?;

    let daemon = spawn_daemon(&env, "N+1", None, None, None)?;
    let _pid = wait_for_pid(&env, "N+1", None).await?;

    let supported_protocol = RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED;
    let unsupported_protocol = supported_protocol.saturating_sub(1);
    let supported = spawn_runner_with_options(
        &env,
        "m6-supported-old-runner",
        "N",
        Some(supported_protocol),
        None,
    )?;
    let unsupported = spawn_runner_with_options(
        &env,
        "m6-unsupported-old-runner",
        "N",
        Some(unsupported_protocol),
        None,
    )?;

    let supported_manifest = wait_for_manifest(&supported.manifest).await?;
    let unsupported_manifest = wait_for_manifest(&unsupported.manifest).await?;
    assert_eq!(
        supported_manifest["runner_protocol_version"],
        supported_protocol
    );
    assert_eq!(
        unsupported_manifest["runner_protocol_version"],
        unsupported_protocol
    );

    let supported_events = wait_for_events(&env, "m6-supported-old-runner", 1).await?;
    assert_contiguous_events(&supported_events, 1);
    assert_no_events_for(
        &env,
        "m6-unsupported-old-runner",
        Duration::from_millis(750),
    )
    .await?;
    assert!(
        is_pid_alive(supported.pid),
        "supported old runner died during adoption"
    );
    assert!(
        is_pid_alive(unsupported.pid),
        "unsupported old runner must be rejected without being killed"
    );

    supported.stop().await?;
    unsupported.stop().await?;
    let supported_events = wait_for_events(&env, "m6-supported-old-runner", 2).await?;
    assert_contiguous_events(&supported_events, 2);
    assert_no_events_for(
        &env,
        "m6-unsupported-old-runner",
        Duration::from_millis(300),
    )
    .await?;

    std::fs::write(
        env.evidence_dir.join("assertions.json"),
        serde_json::to_vec_pretty(&json!({
            "supported_protocol": supported_protocol,
            "unsupported_protocol": unsupported_protocol,
            "supported_runner_adopted": true,
            "unsupported_runner_rejected_without_kill": true,
        }))?,
    )?;

    daemon.stop().await;
    Ok(())
}

// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_hot_upgrade_multi_session_runner_survival() -> Result<()> {
    let evidence = run_m3_scenario("e2e_hot_upgrade_multi_session_runner_survival").await?;
    assert_eq!(evidence.assertions["old_runners_survived_upgrade"], true);
    Ok(())
}

// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_hot_upgrade_new_sessions_use_new_runner_version() -> Result<()> {
    let evidence = run_m3_scenario("e2e_hot_upgrade_new_sessions_use_new_runner_version").await?;
    assert_eq!(
        evidence.assertions["new_sessions_use_new_runner_version"],
        true
    );
    Ok(())
}

// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_hot_upgrade_rest_sse_acp_reconnect_from_cursors() -> Result<()> {
    let evidence = run_m3_scenario("e2e_hot_upgrade_rest_sse_acp_reconnect_from_cursors").await?;
    assert_eq!(evidence.assertions["sse_reconnect_exact_cursor"], true);
    assert_eq!(
        evidence.assertions["upgrade_window_terminal_event_exact_cursor"],
        true
    );
    assert_eq!(
        evidence.assertions["acp_json_rpc_replay_exact_cursor"],
        true
    );
    assert_eq!(evidence.cursors_events["acp_connectable_before"], true);
    assert_eq!(evidence.cursors_events["acp_connectable_after"], true);
    Ok(())
}

// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_hot_upgrade_follower_socket_survives_daemon_handoff() -> Result<()> {
    let evidence =
        run_m3_scenario("e2e_hot_upgrade_follower_socket_survives_daemon_handoff").await?;
    let pre_upgrade = evidence.followers["pre_upgrade_open_through_stop"]
        .as_str()
        .context("missing pre-upgrade follower transcript")?;
    let post_upgrade = evidence.followers["post_upgrade_open_through_stop"]
        .as_str()
        .context("missing post-upgrade follower transcript")?;
    assert_transcript_markers("m3-session-a", pre_upgrade);
    assert_transcript_markers("m3-session-a", post_upgrade);
    Ok(())
}

/// A runner killed outright (an OOM kill, a host crash) never removes its live
/// reference, and the stale reference blocked every later hand-over: on
/// 2026-11-05 nixos-ci-bare-002's rollout failed with "live runner reference
/// runner-… points at dead pid 563153", left from the crash that had killed
/// the host's user systemd hours earlier (`specs/Live-Upgrades.md`
/// § Daemon replacement). A reference whose process is gone (its pid dead, or
/// reused by a process that started at another time than the one recorded)
/// is removed and the hand-over proceeds; a live runner's reference is
/// adopted as before, and no process is signalled.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_public_activation_reaps_runner_references_whose_process_is_gone() -> Result<()> {
    let test_name = "e2e_public_activation_reaps_runner_references_whose_process_is_gone";
    let env = M3Env::new(test_name)?;
    std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;

    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let version_np1 = VersionId::new("N-plus-1-stale-runner")?;
    let root_n = stage_activation_payload(&store, &version_n)?;
    let root_np1 = stage_activation_payload_with_daemon(&store, &version_np1, &env.ah_bin)?;
    store.activate_version(&version_n)?;

    let rest_port = reserve_rest_port()?;
    let rest_bridge_url = format!("http://127.0.0.1:{rest_port}");
    let mut daemon_n = spawn_daemon(&env, "N", None, Some(rest_port), Some(&rest_bridge_url))?;
    let pid_n = wait_for_pid(&env, "N", None).await?;

    // A live runner, with its reference as the recorder writes it.
    let runner = spawn_runner_with_options(&env, "m6-stale-ref-live", "N", None, Some(&root_n))?;
    let runner_pid = runner.pid;
    wait_for_manifest(&runner.manifest).await?;
    write_runner_live_reference(
        &store,
        &runner,
        &version_n,
        &root_n,
        RUNNER_PROTOCOL_VERSION_CURRENT,
    )?;
    wait_for_events(&env, "m6-stale-ref-live", 1).await?;

    // The crash's leftover: a runner reference to a pid that has exited.
    let mut exited = std::process::Command::new("true").spawn()?;
    let dead_pid = exited.id();
    exited.wait()?;
    let mut dead = LiveReference::activation_runner(
        format!("runner-crashed-session-{dead_pid}"),
        dead_pid,
        version_n.clone(),
        &root_n,
    );
    dead.metadata.insert("session_id".to_string(), "crashed-session".to_string());
    dead.metadata.insert(
        "runner_protocol_version".to_string(),
        RUNNER_PROTOCOL_VERSION_CURRENT.to_string(),
    );
    store.write_live_reference(&dead)?;

    // A reference whose pid now belongs to another process: it is alive, but
    // started at another time than the one the runner recorded.
    // Killed and reaped on every exit from the test.
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let reuser = KillOnDrop(std::process::Command::new("sleep").arg("120").spawn()?);
    let reused_pid = reuser.0.id();
    let mut reused = LiveReference::activation_runner(
        format!("runner-reused-session-{reused_pid}"),
        reused_pid,
        version_n.clone(),
        &root_n,
    );
    reused.metadata.insert("session_id".to_string(), "reused-session".to_string());
    reused.metadata.insert(
        "runner_protocol_version".to_string(),
        RUNNER_PROTOCOL_VERSION_CURRENT.to_string(),
    );
    reused.metadata.insert("process_start_ticks".to_string(), "1".to_string());
    store.write_live_reference(&reused)?;

    let activation_output = run_public_activation_with_fault_env(
        &env,
        &root_np1,
        &version_np1,
        "AH_TEST_NO_FAULT",
        "1",
        "public-activation-stale-runner-references",
    )
    .await?;
    let activation_stderr = String::from_utf8_lossy(&activation_output.stderr).into_owned();
    let remaining = store.live_references()?;
    let references: Vec<String> =
        remaining.iter().map(|reference| reference.reference_id.clone()).collect();
    // The reference the live runner wrote itself carries its start time.
    let own_reference_ticks = remaining
        .iter()
        .find(|reference| reference.reference_id.starts_with("runner-m6-stale-ref-live-"))
        .and_then(|reference| {
            reference
                .metadata
                .get(ah_server::session_adoption::RUNNER_PROCESS_START_TICKS)
                .cloned()
        });
    std::fs::write(
        env.evidence_dir.join("stale-runner-references.json"),
        serde_json::to_vec_pretty(&json!({
            "activation_status": activation_output.status.code(),
            "references_after": references,
            "dead_pid": dead_pid,
            "reused_pid": reused_pid,
        }))?,
    )?;
    let reuser_alive = is_pid_alive(reused_pid);
    drop(reuser);
    assert!(
        activation_output.status.success(),
        "a runner reference whose process is gone must not block the hand-over; stderr: {activation_stderr}; evidence: {}",
        env.evidence_dir.display()
    );

    // The predecessor leaves. Its exit status is not this test's subject: it
    // sometimes exits 1 ("daemon REST server exited unexpectedly") after a
    // completed hand-over (issue
    // 2026-11-05-hot-upgrade-m3-runners-do-not-exit-after-their-stop-file).
    tokio::time::timeout(Duration::from_secs(5), daemon_n.child.wait())
        .await
        .context("the predecessor did not exit after the hand-over")??;
    let successor_identity = ah_cli::daemon::payload_version_for_executable(&env.ah_bin);
    let successor = wait_for_pid(&env, &successor_identity, Some(pid_n.pid)).await?;
    assert_ne!(successor.pid, pid_n.pid);
    assert_eq!(store.current_version()?.as_ref(), Some(&version_np1));
    assert!(
        !references.contains(&dead.reference_id),
        "the dead runner's reference is removed: {references:?}"
    );
    assert!(
        !references.contains(&reused.reference_id),
        "a reference whose pid was reused is removed: {references:?}"
    );
    assert!(
        references.iter().any(|id| id == &format!("runner-{}", runner.session_id)),
        "the live runner's reference is kept: {references:?}"
    );
    assert!(
        references.iter().any(|id| id.starts_with("runner-m6-stale-ref-live-")),
        "the reference the live runner wrote itself, with its start time, is kept: {references:?}"
    );
    assert_eq!(
        own_reference_ticks,
        ah_server::session_adoption::RecorderProcess::of(runner_pid)
            .start_ticks
            .map(|ticks| ticks.to_string()),
        "the runner records its own start time with its reference"
    );
    assert!(
        reuser_alive,
        "the process now holding a reused pid is never signalled"
    );
    assert!(
        is_pid_alive(runner_pid),
        "the live runner survives the hand-over"
    );

    // Stopped without asserting its exit: on agents today a runner does not exit
    // after its stop file in any M3 scenario (issue
    // 2026-11-05-hot-upgrade-m3-runners-do-not-exit-after-their-stop-file); the
    // drop guard signals it.
    runner.request_stop()?;
    drop(runner);
    let _ = unsafe { libc::kill(successor.pid as libc::pid_t, libc::SIGTERM) };
    Ok(())
}

// ---------------------------------------------------------------------------
// The same guarantees through the in-place hand-over (macOS)
// ---------------------------------------------------------------------------
//
// On macOS an activation hands the daemon over by exec in place
// (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", operator
// decision 2026-11-20): the daemon drains, keeps its listening sockets and PID
// file, and execs the new build under its own pid. The scenarios below hold
// that hand-over to the guarantees the overlapping one is held to above. The
// daemon runs from an app bundle's daemon binary, which the test updates in
// place before the public activation (`common/in_place_handover.rs`). What
// cannot carry over is stated by the spec and asserted instead: the daemon
// keeps its pid (no predecessor exits), and the REST listener is passed
// across the exec (the same port, never rebound).

/// How long a follower of the in-place scenario stays open: from before the
/// hand-over until its session ends, across a daemon exec that can take
/// minutes on a loaded host.
#[cfg(target_os = "macos")]
const IN_PLACE_FOLLOWER_OPEN_FOR: Duration = Duration::from_secs(900);

/// Start the public macOS activation of the bundle's (updated) daemon binary,
/// which asks the daemon to exec it in place; its output is written to the
/// evidence directory under `label` and to the test's log.
#[cfg(target_os = "macos")]
fn spawn_in_place_activation(
    env: &M3Env,
    label: &str,
) -> Result<JoinHandle<Result<std::process::Output>>> {
    let mut cmd = env.command();
    cmd.args(in_place_handover::bundle_activation_args(
        &env.bundle_bin,
        &env.activation_store,
        &env.pid_file,
    ))
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let child = cmd.spawn().context("running the in-place activation")?;
    let (env, label) = (env.clone(), label.to_string());
    Ok(tokio::spawn(async move {
        let output = child.wait_with_output().await.context("waiting for the activation")?;
        std::fs::write(
            env.evidence_dir.join(format!("{label}.stdout.log")),
            &output.stdout,
        )?;
        std::fs::write(
            env.evidence_dir.join(format!("{label}.stderr.log")),
            &output.stderr,
        )?;
        env.log(format!(
            "{label}: {:?}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    }))
}

/// Start this environment's daemon from the app bundle's daemon binary,
/// stamped `version`, with `extra_env`, and wait for its PID file.
#[cfg(target_os = "macos")]
async fn start_bundle_daemon(
    env: &M3Env,
    version: &str,
    rest_port: u16,
    extra_env: &[(&str, &Path)],
) -> Result<(DaemonProc, DaemonPidFile)> {
    let rest_bridge_url = format!("http://127.0.0.1:{rest_port}");
    let mut cmd = daemon_command(
        env,
        &env.bundle_bin,
        version,
        Some(rest_port),
        Some(&rest_bridge_url),
    );
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let daemon = spawn_daemon_command(env, cmd, version)?;
    let pid = daemon.child.id().context("daemon child has no pid")?;
    let pid_file = wait_for_pid_file_within(
        env,
        IN_PLACE_BOUND,
        &format!("pid {pid} and version {version}"),
        |pf| pf.pid == pid && pf.version == version,
    )
    .await?;
    env.log(format!("daemon {version} serving as pid {pid}"));
    Ok((daemon, pid_file))
}

/// Wait for the PID file the image exec'd in place from the bundle
/// republished: the daemon's pid, a new start time, and the bundle's binary
/// (the new build) as its identity.
#[cfg(target_os = "macos")]
async fn wait_for_the_in_place_image(env: &M3Env, before: &DaemonPidFile) -> Result<DaemonPidFile> {
    wait_for_pid_file_within(
        env,
        IN_PLACE_BOUND,
        &format!(
            "pid {} republished by the image exec'd from {}",
            before.pid,
            env.bundle_bin.display()
        ),
        |pf| in_place_handover::republished_by_the_bundle_image(pf, before, &env.bundle_bin),
    )
    .await
}

/// The status (`running`, `completed`, …) an SSE session event carries, if it
/// is a status event.
#[cfg(target_os = "macos")]
fn sse_status(value: &Value) -> Option<String> {
    (value.get("type").and_then(Value::as_str) == Some("status"))
        .then(|| value.get("status").and_then(Value::as_str).map(str::to_string))
        .flatten()
}

/// The statuses of an SSE history, in order.
#[cfg(target_os = "macos")]
fn sse_statuses(events: &[(usize, Value)]) -> Vec<String> {
    events.iter().filter_map(|(_, value)| sse_status(value)).collect()
}

/// The ids of an SSE history, in order.
#[cfg(target_os = "macos")]
fn sse_ids(events: &[(usize, Value)]) -> Vec<usize> {
    events.iter().map(|(id, _)| *id).collect()
}

/// The ids of `full` after `cursor`: what a reconnect from it must return.
#[cfg(target_os = "macos")]
fn sse_ids_after(full: &[(usize, Value)], cursor: usize) -> Vec<usize> {
    full.iter().map(|(id, _)| *id).filter(|id| *id > cursor).collect()
}

/// The id of the first status event `status` of an SSE history.
#[cfg(target_os = "macos")]
fn sse_status_id(events: &[(usize, Value)], status: &str) -> Option<usize> {
    events
        .iter()
        .find(|(_, value)| sse_status(value).as_deref() == Some(status))
        .map(|(id, _)| *id)
}

/// [`run_m3_scenario`] through the in-place hand-over: three sessions run
/// across it, one of them ends inside it (after the daemon drained, right
/// before its exec), a follower stays open across it, a new session starts
/// after it, and the REST/SSE and ACP histories are read from cursors on both
/// sides of it. Returns the evidence and the test's root (removed by the
/// caller once its assertions pass).
#[cfg(target_os = "macos")]
async fn run_m3_in_place_scenario(test_name: &str) -> Result<(ScenarioEvidence, PathBuf)> {
    use ah_server::exec_handover::{ExecStage, read_exec_record, test_hold_entered_path};

    let env = M3Env::new_in_place(test_name)?;
    std::fs::create_dir_all(env.root.join("N"))?;
    std::fs::create_dir_all(env.root.join("N+1"))?;
    // The test hook that holds the daemon right before its exec, after the
    // drain and the shutdown sequence, while the file exists: the upgrade
    // window, made deterministic.
    let hold = env.root.join("exec-hold");
    let rest_port = reserve_rest_port()?;
    let (mut daemon, pid_n) = start_bundle_daemon(
        &env,
        "N",
        rest_port,
        &[(ah_server::exec_handover::TEST_HOLD_FILE_ENV, &hold)],
    )
    .await?;
    let rest_n = pid_n.rest.clone().context("daemon N rest endpoint")?;

    let runner_a = spawn_runner(&env, "m3-session-a", "N")?;
    let runner_b = spawn_runner(&env, "m3-session-b", "N")?;
    let runner_c = spawn_runner(&env, "m3-session-c", "N")?;
    let old_runner_pids = BTreeMap::from([
        (runner_a.session_id.clone(), runner_a.pid),
        (runner_b.session_id.clone(), runner_b.pid),
        (runner_c.session_id.clone(), runner_c.pid),
    ]);
    let manifest_a = wait_for_manifest_within(&runner_a.manifest, IN_PLACE_BOUND).await?;
    let manifest_b = wait_for_manifest_within(&runner_b.manifest, IN_PLACE_BOUND).await?;
    let manifest_c = wait_for_manifest_within(&runner_c.manifest, IN_PLACE_BOUND).await?;
    for runner in [&runner_a, &runner_b, &runner_c] {
        wait_for_path_within(&runner.session_sock, IN_PLACE_BOUND).await?;
    }

    let pre_upgrade_follower =
        FollowerProbe::connect_for(&runner_a.session_sock, IN_PLACE_FOLLOWER_OPEN_FOR).await?;
    pre_upgrade_follower.wait_contains("m3-session-a:pre").await?;
    pre_upgrade_follower.wait_contains("m3-session-a:tick").await?;

    for session in old_runner_pids.keys() {
        let events = wait_for_events_within(&env, session, 1, IN_PLACE_BOUND).await?;
        assert_contiguous_events(&events, 1);
    }
    let sse_before = fetch_sse_history(&rest_n, "m3-session-a", 0, 1).await?;
    assert_eq!(
        sse_statuses(&sse_before),
        vec!["running".to_string()],
        "pre-upgrade SSE history exposes exactly the running status; {}",
        env.hint()
    );
    // The cursor a client holds after the running status.
    let cursor_a = sse_status_id(&sse_before, "running").context("the running status's id")?;
    let acp_before_statuses =
        acp_load_statuses(&env.acp_sock, "m3-session-a", 0, &["running"], false).await?;
    let acp_before = acp_connectable(&env.acp_sock).await;
    assert!(
        acp_before,
        "ACP socket must remain connectable before upgrade after JSON-RPC load; {}",
        env.hint()
    );

    // The app update replaces the bundle's daemon binary in place; the
    // activation asks the daemon to exec it.
    in_place_handover::update_bundle_in_place(&env.bundle_bin);
    in_place_handover::warm(&env.bundle_bin);
    std::fs::write(&hold, b"hold")?;
    let upgrade_spawned_at_unix_ms = unix_ms();
    let activation = spawn_in_place_activation(&env, "in-place-activation")?;
    wait_for_path_within(&test_hold_entered_path(&hold), IN_PLACE_BOUND)
        .await
        .with_context(|| format!("the daemon never reached its exec; {}", env.hint()))?;
    // Inside the window: the daemon drained and is about to exec.
    let stage_in_window = read_exec_record(&env.pid_file).map(|record| record.stage);
    let upgrade_window_stop_requested_at_unix_ms = unix_ms();
    runner_b.request_stop()?;
    // Released at once: the hold is inside the daemon's shutdown sequence,
    // which its watchdog bounds. Runner b ends across the exec, as a session
    // ends across an overlapping hand-over.
    std::fs::remove_file(&hold)?;
    runner_b.wait_within(IN_PLACE_BOUND).await?;
    let activation_output = activation.await.context("the activation task panicked")??;
    assert!(
        activation_output.status.success(),
        "the in-place activation failed: {}; {}",
        String::from_utf8_lossy(&activation_output.stderr),
        env.hint()
    );
    // The PID file the image exec'd in place republished: the same pid, a new
    // start time. Which build it identifies itself by is evidence of its own
    // (`new_sessions_use_new_runner_version`).
    let pid_np1 = wait_for_pid_file_within(
        &env,
        IN_PLACE_BOUND,
        &format!("pid {} republished by a new image", pid_n.pid),
        |pf| pf.pid == pid_n.pid && pf.started_at != pid_n.started_at,
    )
    .await?;
    let pid_np1_observed_at_unix_ms = unix_ms();
    env.log(format!(
        "stage in the window: {stage_in_window:?}; republished: {pid_np1:?}"
    ));
    assert_eq!(
        stage_in_window,
        Some(ExecStage::ExecPending),
        "the upgrade-window runner stop must be requested inside the hand-over, after the drain \
         and before the exec; {}",
        env.hint()
    );
    assert!(
        upgrade_window_stop_requested_at_unix_ms < pid_np1_observed_at_unix_ms,
        "upgrade-window runner stop must be requested before the test observes the new image's pid file"
    );
    assert_eq!(
        read_exec_record(&env.pid_file).map(|record| record.stage),
        Some(ExecStage::Serving),
        "{}",
        env.hint()
    );
    // The guarantee in place of the predecessor's exit: the same process,
    // still running, now serves as a new image.
    assert_eq!(
        pid_np1.pid,
        pid_n.pid,
        "the daemon keeps its pid; {}",
        env.hint()
    );
    let daemon_kept_running = matches!(daemon.child.try_wait(), Ok(None));
    assert!(
        daemon_kept_running,
        "the daemon process (the job) still runs after the exec; {}",
        env.hint()
    );
    assert_eq!(
        pid_np1.rest,
        pid_n.rest,
        "the REST listener was passed across the exec, not rebound; {}",
        env.hint()
    );

    let surviving_old_runner_pids = BTreeMap::from([
        (runner_a.session_id.clone(), runner_a.pid),
        (runner_c.session_id.clone(), runner_c.pid),
    ]);
    for (session, pid) in &surviving_old_runner_pids {
        assert!(
            is_pid_alive(*pid),
            "old runner {session} pid {pid} must survive the in-place hand-over; {}",
            env.hint()
        );
    }
    for manifest in [&manifest_a, &manifest_b, &manifest_c] {
        assert_eq!(manifest["payload_version"], "N");
    }

    let post_upgrade_follower =
        FollowerProbe::connect_for(&runner_a.session_sock, IN_PLACE_FOLLOWER_OPEN_FOR).await?;
    post_upgrade_follower.wait_contains("m3-session-a:pre").await?;
    post_upgrade_follower.wait_contains("m3-session-a:tick").await?;

    let runner_new = spawn_runner(&env, "m3-session-new", "N+1")?;
    let manifest_new = wait_for_manifest_within(&runner_new.manifest, IN_PLACE_BOUND).await?;
    assert_eq!(manifest_new["payload_version"], "N+1");
    assert!(
        is_pid_alive(runner_new.pid),
        "post-upgrade runner pid must be alive; {}",
        env.hint()
    );
    // The program the sessions the daemon starts run (`AH_BIN`, else its
    // identity executable) is the new build at the bundle path.
    let new_identity_executable = in_place_handover::identity_executable(&pid_np1);

    let runner_a_pid = runner_a.pid;
    runner_a.stop_within(IN_PLACE_BOUND).await?;
    runner_c.stop_within(IN_PLACE_BOUND).await?;
    runner_new.stop_within(IN_PLACE_BOUND).await?;
    // The runners' connections to the daemon ended at the exec and were made
    // again to the new image (accepted connections end at the exec,
    // `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)"); the
    // exact events below show that nothing of their sessions was lost.
    let reconnected: BTreeMap<_, _> = surviving_old_runner_pids
        .keys()
        .map(|session| (session.clone(), recorder_link_reestablished(&env, session)))
        .collect();
    assert!(
        reconnected.values().all(|done| *done),
        "every surviving runner re-establishes its control link to the exec'd image: {reconnected:?}; {}",
        env.hint()
    );

    let pre_upgrade_follower_transcript = pre_upgrade_follower.finish().await?;
    let post_upgrade_follower_transcript = post_upgrade_follower.finish().await?;
    assert_transcript_markers("m3-session-a", &pre_upgrade_follower_transcript);
    assert_transcript_markers("m3-session-a", &post_upgrade_follower_transcript);

    let mut event_counts = BTreeMap::new();
    for session in [
        "m3-session-a",
        "m3-session-b",
        "m3-session-c",
        "m3-session-new",
    ] {
        let events = wait_for_events_within(&env, session, 2, IN_PLACE_BOUND).await?;
        assert_contiguous_events(&events, 2);
        event_counts.insert(session.to_string(), events.len());
    }

    let rest_np1 = pid_np1.rest.clone().context("the new image's rest endpoint")?;
    // Every reconnect from a cursor returns exactly the history after it: the
    // same ids, none lost and none repeated, as the full history from the
    // start (the recorder's monitoring profile events included).
    let sse_full_a = fetch_sse_history(&rest_np1, "m3-session-a", 0, 2).await?;
    let sse_after = fetch_sse_history(&rest_np1, "m3-session-a", cursor_a, 1).await?;
    assert_eq!(
        sse_statuses(&sse_full_a),
        vec!["running".to_string(), "completed".to_string()],
        "the full SSE history of session a is its start and its end; {}",
        env.hint()
    );
    assert_eq!(
        sse_ids(&sse_after),
        sse_ids_after(&sse_full_a, cursor_a),
        "SSE reconnect from the running cursor returns exactly the history after it; {}",
        env.hint()
    );
    assert_eq!(
        sse_statuses(&sse_after),
        vec!["completed".to_string()],
        "SSE reconnect from the running cursor returns only the completed status; {}",
        env.hint()
    );
    let sse_window_full = fetch_sse_history(&rest_np1, "m3-session-b", 0, 2).await?;
    let cursor_b_running =
        sse_status_id(&sse_window_full, "running").context("session b's running id")?;
    let cursor_b_completed =
        sse_status_id(&sse_window_full, "completed").context("session b's completed id")?;
    let sse_window_after_running =
        fetch_sse_history(&rest_np1, "m3-session-b", cursor_b_running, 1).await?;
    let sse_window_after_completed =
        fetch_sse_history(&rest_np1, "m3-session-b", cursor_b_completed, 0).await?;
    assert_eq!(
        sse_statuses(&sse_window_full),
        vec!["running".to_string(), "completed".to_string()],
        "the upgrade-window runner's stream is exactly its start and its end; {}",
        env.hint()
    );
    assert_eq!(
        sse_ids(&sse_window_after_running),
        sse_ids_after(&sse_window_full, cursor_b_running),
        "upgrade-window runner reconnect from the running cursor returns exactly the history after it; {}",
        env.hint()
    );
    assert_eq!(
        sse_statuses(&sse_window_after_running),
        vec!["completed".to_string()],
        "upgrade-window runner reconnect from the running cursor returns only the completed status; {}",
        env.hint()
    );
    assert!(
        sse_statuses(&sse_window_after_completed).is_empty()
            && sse_ids(&sse_window_after_completed)
                == sse_ids_after(&sse_window_full, cursor_b_completed),
        "upgrade-window runner reconnect from the terminal cursor returns no duplicates: {:?}; {}",
        sse_ids(&sse_window_after_completed),
        env.hint()
    );

    let acp_after = acp_connectable(&env.acp_sock).await;
    let acp_after_statuses = acp_load_statuses(
        &env.acp_sock,
        "m3-session-a",
        cursor_a,
        &["completed"],
        true,
    )
    .await?;
    assert!(
        acp_before && acp_after,
        "ACP socket must be connectable before and after the in-place hand-over; {}",
        env.hint()
    );

    let old_versions: BTreeSet<_> = [&manifest_a, &manifest_b, &manifest_c]
        .into_iter()
        .map(|manifest| manifest["payload_version"].as_str().unwrap_or_default().to_string())
        .collect();
    let new_build_serves = in_place_handover::canonical(&new_identity_executable)
        == in_place_handover::canonical(&env.bundle_bin);

    let evidence = ScenarioEvidence {
        processes: json!({
            "daemon_before": {"pid": pid_n.pid, "version": pid_n.version, "started_at": pid_n.started_at},
            "daemon_after": {"pid": pid_np1.pid, "version": pid_np1.version, "started_at": pid_np1.started_at},
            "old_runners": old_runner_pids,
            "surviving_old_runners": surviving_old_runner_pids,
            "upgrade_window_terminal_runner": {"session_id": "m3-session-b", "pid": manifest_b["pid"]},
            "new_runner": {"session_id": "m3-session-new", "pid": manifest_new["pid"]},
            "runner_a_pid_after_stop": runner_a_pid
        }),
        versions: json!({
            "old_runner_versions": old_versions,
            "new_runner_version": manifest_new["payload_version"],
            "daemon_versions": [pid_n.version, pid_np1.version],
            "new_identity_executable": new_identity_executable,
        }),
        cursors_events: json!({
            "event_counts": event_counts,
            "sse_before_ids": sse_ids(&sse_before),
            "sse_full_a_ids": sse_ids(&sse_full_a),
            "sse_after_ids": sse_ids(&sse_after),
            "sse_cursor_a": cursor_a,
            "upgrade_window_runner_full_ids": sse_ids(&sse_window_full),
            "upgrade_window_runner_after_running_ids": sse_ids(&sse_window_after_running),
            "upgrade_window_runner_after_completed_ids": sse_ids(&sse_window_after_completed),
            "upgrade_spawned_at_unix_ms": upgrade_spawned_at_unix_ms,
            "upgrade_window_stop_requested_at_unix_ms": upgrade_window_stop_requested_at_unix_ms,
            "stage_in_upgrade_window": format!("{stage_in_window:?}"),
            "pid_np1_observed_at_unix_ms": pid_np1_observed_at_unix_ms,
            "acp_connectable_before": acp_before,
            "acp_connectable_after": acp_after,
            "acp_before_statuses": acp_before_statuses,
            "acp_after_cursor_1_statuses": acp_after_statuses,
            "runner_links_reestablished": reconnected,
        }),
        followers: json!({
            "pre_upgrade_open_through_stop": pre_upgrade_follower_transcript,
            "post_upgrade_open_through_stop": post_upgrade_follower_transcript,
        }),
        assertions: json!({
            "daemon_kept_its_pid": pid_np1.pid == pid_n.pid && daemon_kept_running,
            "old_runners_survived_upgrade": true,
            "new_sessions_use_new_runner_version": manifest_new["payload_version"] == "N+1"
                && new_build_serves,
            "sse_reconnect_exact_cursor": sse_ids(&sse_after) == sse_ids_after(&sse_full_a, cursor_a)
                && sse_statuses(&sse_after) == ["completed"],
            "upgrade_window_terminal_event_exact_cursor": sse_statuses(&sse_window_full)
                == ["running", "completed"]
                && sse_ids(&sse_window_after_running)
                    == sse_ids_after(&sse_window_full, cursor_b_running)
                && sse_statuses(&sse_window_after_completed).is_empty()
                && sse_ids(&sse_window_after_completed)
                    == sse_ids_after(&sse_window_full, cursor_b_completed),
            "acp_json_rpc_replay_exact_cursor": acp_after_statuses == vec!["completed".to_string()],
            "follower_socket_runner_owned": true,
            "listeners_passed_across_exec": pid_np1.rest == pid_n.rest,
        }),
    };
    for (name, value) in [
        ("processes.json", &evidence.processes),
        ("versions.json", &evidence.versions),
        ("cursors-events.json", &evidence.cursors_events),
        ("follower-transcripts.json", &evidence.followers),
        ("assertions.json", &evidence.assertions),
    ] {
        std::fs::write(
            env.evidence_dir.join(name),
            serde_json::to_vec_pretty(value)?,
        )?;
    }

    daemon.stop().await;
    Ok((evidence, env.root.clone()))
}

/// Whether the runner of `session_id` logged that its control link to the task
/// manager was re-established (a lost link reconnects,
/// `ah_tui::recorder_control_link`), in this test's shared log.
#[cfg(target_os = "macos")]
fn recorder_link_reestablished(env: &M3Env, session_id: &str) -> bool {
    std::fs::read_to_string(env.root.join("daemon.log"))
        .unwrap_or_default()
        .lines()
        .any(|line| {
            line.contains("recorder control link re-established") && line.contains(session_id)
        })
}

/// Remove a passed in-place test's root: it holds copies of `ah` (the
/// bundle's and the daemon's preserved previous build). A failed test keeps it
/// as evidence.
#[cfg(target_os = "macos")]
fn remove_passed_root(root: &Path) {
    let _ = std::fs::remove_dir_all(root);
}

/// `e2e_hot_upgrade_multi_session_runner_survival` through the in-place
/// hand-over: every running session's runner survives the daemon's exec.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_in_place_handover_multi_session_runner_survival() -> Result<()> {
    let (evidence, root) =
        run_m3_in_place_scenario("e2e_in_place_handover_multi_session_runner_survival").await?;
    assert_eq!(evidence.assertions["old_runners_survived_upgrade"], true);
    assert_eq!(evidence.assertions["daemon_kept_its_pid"], true);
    remove_passed_root(&root);
    Ok(())
}

/// `e2e_hot_upgrade_new_sessions_use_new_runner_version` through the in-place
/// hand-over: a session started after the exec runs the new runner version,
/// and the daemon that records it identifies itself by the new build.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_in_place_handover_new_sessions_use_new_runner_version() -> Result<()> {
    let (evidence, root) =
        run_m3_in_place_scenario("e2e_in_place_handover_new_sessions_use_new_runner_version")
            .await?;
    assert_eq!(
        evidence.assertions["new_sessions_use_new_runner_version"],
        true
    );
    remove_passed_root(&root);
    Ok(())
}

/// `e2e_hot_upgrade_rest_sse_acp_reconnect_from_cursors` through the in-place
/// hand-over: SSE and ACP clients reconnect from their cursors to the image
/// exec'd in place, without a lost or repeated event.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_in_place_handover_rest_sse_acp_reconnect_from_cursors() -> Result<()> {
    let (evidence, root) =
        run_m3_in_place_scenario("e2e_in_place_handover_rest_sse_acp_reconnect_from_cursors")
            .await?;
    assert_eq!(evidence.assertions["sse_reconnect_exact_cursor"], true);
    assert_eq!(
        evidence.assertions["upgrade_window_terminal_event_exact_cursor"],
        true
    );
    assert_eq!(
        evidence.assertions["acp_json_rpc_replay_exact_cursor"],
        true
    );
    assert_eq!(evidence.cursors_events["acp_connectable_before"], true);
    assert_eq!(evidence.cursors_events["acp_connectable_after"], true);
    assert_eq!(evidence.assertions["listeners_passed_across_exec"], true);
    remove_passed_root(&root);
    Ok(())
}

/// `e2e_hot_upgrade_follower_socket_survives_daemon_handoff` through the
/// in-place hand-over: a follower open across the exec reads the session to
/// its end, and one opened after it reads it from the start.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_in_place_handover_follower_socket_survives() -> Result<()> {
    let (evidence, root) =
        run_m3_in_place_scenario("e2e_in_place_handover_follower_socket_survives").await?;
    let pre_upgrade = evidence.followers["pre_upgrade_open_through_stop"]
        .as_str()
        .context("missing pre-upgrade follower transcript")?;
    let post_upgrade = evidence.followers["post_upgrade_open_through_stop"]
        .as_str()
        .context("missing post-upgrade follower transcript")?;
    assert_transcript_markers("m3-session-a", pre_upgrade);
    assert_transcript_markers("m3-session-a", post_upgrade);
    remove_passed_root(&root);
    Ok(())
}

/// `e2e_public_activation_reaps_runner_references_whose_process_is_gone`
/// through the in-place hand-over (`specs/Live-Upgrades.md` § Defects, "Stale
/// runner references"): the macOS activation removes a runner reference whose
/// process has exited, the hand-over proceeds, and a live runner's references
/// are kept; no process is signalled. A reference whose pid is alive but
/// records another start time is kept here: off Linux the start time cannot
/// be read, and the spec counts a live pid as the runner then.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_in_place_activation_reaps_runner_references_whose_process_is_gone() -> Result<()> {
    let test_name = "e2e_in_place_activation_reaps_runner_references_whose_process_is_gone";
    let env = M3Env::new_in_place(test_name)?;

    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let root_n = stage_activation_payload(&store, &version_n)?;
    store.activate_version(&version_n)?;

    let rest_port = reserve_rest_port()?;
    let (mut daemon, pid_n) = start_bundle_daemon(&env, "N", rest_port, &[]).await?;

    // A live runner, with its reference as the recorder writes it.
    let runner = spawn_runner_with_options(&env, "m6-stale-ref-live", "N", None, Some(&root_n))?;
    let runner_pid = runner.pid;
    wait_for_manifest_within(&runner.manifest, IN_PLACE_BOUND).await?;
    write_runner_live_reference(
        &store,
        &runner,
        &version_n,
        &root_n,
        RUNNER_PROTOCOL_VERSION_CURRENT,
    )?;
    wait_for_events_within(&env, "m6-stale-ref-live", 1, IN_PLACE_BOUND).await?;

    // The crash's leftover: a runner reference to a pid that has exited.
    let mut exited = std::process::Command::new("true").spawn()?;
    let dead_pid = exited.id();
    exited.wait()?;
    let mut dead = LiveReference::activation_runner(
        format!("runner-crashed-session-{dead_pid}"),
        dead_pid,
        version_n.clone(),
        &root_n,
    );
    dead.metadata.insert("session_id".to_string(), "crashed-session".to_string());
    dead.metadata.insert(
        "runner_protocol_version".to_string(),
        RUNNER_PROTOCOL_VERSION_CURRENT.to_string(),
    );
    store.write_live_reference(&dead)?;

    // A reference whose pid now belongs to another process (alive, recorded
    // with another start time). Killed and reaped on every exit from the test;
    // it outlives the slowest hand-over this test waits for.
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let reuser = KillOnDrop(std::process::Command::new("sleep").arg("1800").spawn()?);
    let reused_pid = reuser.0.id();
    let mut reused = LiveReference::activation_runner(
        format!("runner-reused-session-{reused_pid}"),
        reused_pid,
        version_n.clone(),
        &root_n,
    );
    reused.metadata.insert("session_id".to_string(), "reused-session".to_string());
    reused.metadata.insert(
        "runner_protocol_version".to_string(),
        RUNNER_PROTOCOL_VERSION_CURRENT.to_string(),
    );
    reused.metadata.insert("process_start_ticks".to_string(), "1".to_string());
    store.write_live_reference(&reused)?;

    in_place_handover::update_bundle_in_place(&env.bundle_bin);
    in_place_handover::warm(&env.bundle_bin);
    let activation_output =
        spawn_in_place_activation(&env, "in-place-activation-stale-references")?
            .await
            .context("the activation task panicked")??;
    let activation_stderr = String::from_utf8_lossy(&activation_output.stderr).into_owned();
    let remaining = store.live_references()?;
    let references: Vec<String> =
        remaining.iter().map(|reference| reference.reference_id.clone()).collect();
    // The reference the live runner wrote itself carries its start time.
    let own_reference_ticks = remaining
        .iter()
        .find(|reference| reference.reference_id.starts_with("runner-m6-stale-ref-live-"))
        .and_then(|reference| {
            reference
                .metadata
                .get(ah_server::session_adoption::RUNNER_PROCESS_START_TICKS)
                .cloned()
        });
    std::fs::write(
        env.evidence_dir.join("stale-runner-references.json"),
        serde_json::to_vec_pretty(&json!({
            "activation_status": activation_output.status.code(),
            "references_after": references,
            "dead_pid": dead_pid,
            "reused_pid": reused_pid,
        }))?,
    )?;
    env.log(format!("references after the activation: {references:?}"));
    let reuser_alive = is_pid_alive(reused_pid);
    drop(reuser);
    assert!(
        activation_output.status.success(),
        "a runner reference whose process is gone must not block the hand-over; stderr: {activation_stderr}; {}",
        env.hint()
    );

    let serving = wait_for_the_in_place_image(&env, &pid_n).await?;
    assert_eq!(
        serving.pid,
        pid_n.pid,
        "handed over in place; {}",
        env.hint()
    );
    assert!(
        matches!(daemon.child.try_wait(), Ok(None)),
        "the daemon process still runs; {}",
        env.hint()
    );
    let installed_dir = env.bundle_bin.parent().context("the bundle's cli directory")?;
    assert_eq!(
        store.current_root()?.map(|root| in_place_handover::canonical(&root)),
        Some(in_place_handover::canonical(installed_dir)),
        "the activation published the bundle's version; {}",
        env.hint()
    );
    assert!(
        !references.contains(&dead.reference_id),
        "the dead runner's reference is removed: {references:?}; {}",
        env.hint()
    );
    assert!(
        references.contains(&reused.reference_id),
        "off Linux a live pid counts as the runner (no start time to compare), so its reference is kept: {references:?}; {}",
        env.hint()
    );
    assert!(
        references.iter().any(|id| id == &format!("runner-{}", runner.session_id)),
        "the live runner's reference is kept: {references:?}; {}",
        env.hint()
    );
    assert!(
        references.iter().any(|id| id.starts_with("runner-m6-stale-ref-live-")),
        "the reference the live runner wrote itself, with its start time, is kept: {references:?}; {}",
        env.hint()
    );
    assert_eq!(
        own_reference_ticks,
        ah_server::session_adoption::RecorderProcess::of(runner_pid)
            .start_ticks
            .map(|ticks| ticks.to_string()),
        "the runner records its own start time with its reference"
    );
    assert!(
        reuser_alive,
        "the process now holding a reused pid is never signalled"
    );
    assert!(
        is_pid_alive(runner_pid),
        "the live runner survives the hand-over"
    );

    // Stopped without asserting its exit, as the overlapping counterpart does
    // (issue 2026-11-05-hot-upgrade-m3-runners-do-not-exit-after-their-stop-file);
    // the drop guard signals it.
    runner.request_stop()?;
    drop(runner);
    daemon.stop().await;
    remove_passed_root(&env.root);
    Ok(())
}

/// `ah upgrade status` (`specs/Live-Upgrades.md` § Display) against a real
/// daemon and real runners: the installed version is the governing store's
/// current root, the daemon is `behind` because its identity names an
/// executable outside that root, and each running session's runner build is
/// the root its own live reference records, `current` or `runner behind`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn upgrade_status_reports_the_daemon_and_each_runner_against_the_installed_version()
-> Result<()> {
    let test_name =
        "upgrade_status_reports_the_daemon_and_each_runner_against_the_installed_version";
    let env = M3Env::new(test_name)?;
    std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;

    // Two installed builds: the older one the daemon and one runner run, and
    // the current one the store names for this daemon.
    let old_root = env.root.join("build-old");
    let new_root = env.root.join("build-new");
    for root in [&old_root, &new_root] {
        std::fs::create_dir_all(root.join("bin"))?;
    }
    let old_root = old_root.canonicalize()?;
    let new_root = new_root.canonicalize()?;
    let store = ActivationStore::open(&env.activation_store)?;
    store.activate_immutable_package_root(
        "package",
        &new_root,
        BTreeMap::from([(
            ah_server::current_build::PID_FILE_METADATA_KEY.to_string(),
            env.pid_file.display().to_string(),
        )]),
    )?;

    // With no daemon running it says so and starts none (the namespace's
    // commands may autostart one: `env.command()` leaves autospawn on).
    let mut cmd = env.command();
    cmd.args(["upgrade", "status"]).stdout(Stdio::piped()).stderr(Stdio::piped());
    let idle = cmd.output().await.context("running ah upgrade status with no daemon")?;
    let idle_stdout = String::from_utf8_lossy(&idle.stdout).into_owned();
    std::fs::write(
        env.evidence_dir.join("upgrade-status-idle.stdout.log"),
        &idle_stdout,
    )?;
    assert!(idle.status.success(), "{idle_stdout}");
    assert_eq!(
        idle_stdout,
        format!("installed\t{}\ndaemon\tnot running\n", new_root.display())
    );
    assert!(!env.pid_file.exists(), "ah upgrade status started a daemon");

    let daemon_identity = format!("old|bin:{}:1:2:3:4:5", old_root.join("bin/ah").display());
    let daemon = spawn_daemon(&env, &daemon_identity, None, None, None)?;
    let daemon_pid = wait_for_pid(&env, &daemon_identity, None).await?.pid;

    let behind = spawn_runner_with_options(&env, "lu-status-behind", "old", None, Some(&old_root))?;
    let current =
        spawn_runner_with_options(&env, "lu-status-current", "new", None, Some(&new_root))?;
    wait_for_events(&env, "lu-status-behind", 1).await?;
    wait_for_events(&env, "lu-status-current", 1).await?;

    let run_status = |args: &'static [&'static str], label: &'static str| {
        let mut cmd = env.command();
        cmd.arg("upgrade").args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        let evidence_dir = env.evidence_dir.clone();
        async move {
            let output = cmd.output().await.context("running ah upgrade status")?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stdout.log")),
                &output.stdout,
            )?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stderr.log")),
                &output.stderr,
            )?;
            anyhow::Ok(output)
        }
    };
    // The daemon lists a session once its recorder has registered.
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        let output = run_status(&["status", "--json"], "upgrade-status-json").await?;
        let parsed: Option<Value> = serde_json::from_slice(&output.stdout).ok();
        let listed = parsed
            .as_ref()
            .and_then(|value| value["sessions"].as_array())
            .map_or(0, |sessions| sessions.len());
        if output.status.success() && listed >= 2 {
            break parsed.expect("parsed above");
        }
        if Instant::now() >= deadline {
            bail!(
                "ah upgrade status never listed both sessions (exit {:?}); stdout: {}; stderr: {}; evidence: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                env.evidence_dir.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };

    assert_eq!(status["installed"]["root"], json!(new_root), "{status:#}");
    assert_eq!(status["daemon"]["pid"], json!(daemon_pid), "{status:#}");
    assert_eq!(
        status["daemon"]["executable"],
        json!(old_root.join("bin/ah")),
        "{status:#}"
    );
    assert_eq!(status["daemon"]["build"], json!("behind"), "{status:#}");
    let session = |id: &str| {
        status["sessions"]
            .as_array()
            .and_then(|sessions| sessions.iter().find(|session| session["session_id"] == json!(id)))
            .cloned()
            .unwrap_or_else(|| panic!("{id} is listed: {status:#}"))
    };
    let behind_row = session("lu-status-behind");
    assert_eq!(
        behind_row["runner"]["root"],
        json!(old_root),
        "{behind_row:#}"
    );
    assert_eq!(
        behind_row["runner"]["pid"],
        json!(behind.pid),
        "{behind_row:#}"
    );
    assert_eq!(
        behind_row["runner_build"],
        json!("behind"),
        "{behind_row:#}"
    );
    let current_row = session("lu-status-current");
    assert_eq!(
        current_row["runner"]["root"],
        json!(new_root),
        "{current_row:#}"
    );
    assert_eq!(
        current_row["runner_build"],
        json!("current"),
        "{current_row:#}"
    );

    let text = run_status(&["status"], "upgrade-status").await?;
    let stdout = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.status.success(), "{stdout}");
    let has_line = |prefix: &str, contains: &str, suffix: &str| {
        stdout.lines().any(|line| {
            line.starts_with(prefix) && line.contains(contains) && line.ends_with(suffix)
        })
    };
    assert_eq!(
        stdout.lines().next(),
        Some(format!("installed\t{}", new_root.display()).as_str()),
        "{stdout}"
    );
    assert!(
        has_line("daemon\t", &daemon_pid.to_string(), "\tbehind"),
        "{stdout}"
    );
    assert!(
        has_line(
            "lu-status-behind\t",
            &old_root.display().to_string(),
            "\trunner behind\tnew-sessions\t-"
        ),
        "{stdout}"
    );
    assert!(
        has_line(
            "lu-status-current\t",
            &new_root.display().to_string(),
            "\tcurrent\tnew-sessions\t-"
        ),
        "{stdout}"
    );

    // Not asserting the runners' exits (issue
    // 2026-11-05-hot-upgrade-m3-runners-do-not-exit-after-their-stop-file);
    // the drop guards signal them and the daemon.
    drop(behind);
    drop(current);
    daemon.stop().await;
    Ok(())
}

/// `runner behind` in `ah session list` (`specs/Live-Upgrades.md` § Display)
/// against a real daemon and real runners: the daemon marks the running
/// session whose live reference names a root outside the installed version,
/// on the list and detail responses, `ah session list` prints it after the
/// status, and `--runner-behind` lists that session only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn session_list_marks_and_filters_the_sessions_whose_runner_is_behind() -> Result<()> {
    let test_name = "session_list_marks_and_filters_the_sessions_whose_runner_is_behind";
    let env = M3Env::new(test_name)?;
    std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;

    let old_root = env.root.join("build-old");
    let new_root = env.root.join("build-new");
    for root in [&old_root, &new_root] {
        std::fs::create_dir_all(root.join("bin"))?;
    }
    let old_root = old_root.canonicalize()?;
    let new_root = new_root.canonicalize()?;
    let store = ActivationStore::open(&env.activation_store)?;
    store.activate_immutable_package_root(
        "package",
        &new_root,
        BTreeMap::from([(
            ah_server::current_build::PID_FILE_METADATA_KEY.to_string(),
            env.pid_file.display().to_string(),
        )]),
    )?;

    let daemon_identity = format!("old|bin:{}:1:2:3:4:5", old_root.join("bin/ah").display());
    let daemon = spawn_daemon(&env, &daemon_identity, None, None, None)?;
    wait_for_pid(&env, &daemon_identity, None).await?;
    let behind = spawn_runner_with_options(&env, "lu-list-behind", "old", None, Some(&old_root))?;
    let current = spawn_runner_with_options(&env, "lu-list-current", "new", None, Some(&new_root))?;
    wait_for_events(&env, "lu-list-behind", 1).await?;
    wait_for_events(&env, "lu-list-current", 1).await?;

    let run_list = |args: &'static [&'static str], label: &'static str| {
        let mut cmd = env.command();
        cmd.args(["session", "list"])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let evidence_dir = env.evidence_dir.clone();
        async move {
            let output = cmd.output().await.context("running ah session list")?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stdout.log")),
                &output.stdout,
            )?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stderr.log")),
                &output.stderr,
            )?;
            anyhow::Ok(output)
        }
    };
    // The daemon lists a session once its recorder has registered.
    let deadline = Instant::now() + Duration::from_secs(20);
    let listed = loop {
        let output = run_list(&["--json", "--status", "running"], "session-list-json").await?;
        let parsed: Option<Value> = serde_json::from_slice(&output.stdout).ok();
        let both =
            parsed
                .as_ref()
                .and_then(|value| value["items"].as_array())
                .is_some_and(|items| {
                    ["lu-list-behind", "lu-list-current"]
                        .iter()
                        .all(|id| items.iter().any(|item| item["id"] == json!(id)))
                });
        if output.status.success() && both {
            break parsed.expect("parsed above");
        }
        if Instant::now() >= deadline {
            bail!(
                "ah session list never listed both sessions (exit {:?}); stdout: {}; stderr: {}; evidence: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                env.evidence_dir.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let item = |id: &str| {
        listed["items"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == json!(id)))
            .cloned()
            .unwrap_or_else(|| panic!("{id} is listed: {listed:#}"))
    };
    assert_eq!(
        item("lu-list-behind")["runner_behind"],
        json!(true),
        "{listed:#}"
    );
    assert!(
        item("lu-list-current").get("runner_behind").is_none(),
        "{listed:#}"
    );

    let mut show = env.command();
    show.args(["session", "show", "lu-list-behind", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let shown = show.output().await.context("running ah session show")?;
    std::fs::write(
        env.evidence_dir.join("session-show.stdout.log"),
        &shown.stdout,
    )?;
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let shown: Value = serde_json::from_slice(&shown.stdout)?;
    let detail = shown.get("session").unwrap_or(&shown);
    assert_eq!(detail["runner_behind"], json!(true), "{shown:#}");

    let text = run_list(&["--status", "running"], "session-list").await?;
    let stdout = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.status.success(), "{stdout}");
    let row = |id: &str| {
        stdout
            .lines()
            .find(|line| line.starts_with(&format!("{id}\t")))
            .unwrap_or_else(|| panic!("{id} has a row: {stdout}"))
            .to_string()
    };
    assert!(
        row("lu-list-behind").starts_with("lu-list-behind\trunning\trunner behind"),
        "{stdout}"
    );
    assert!(
        !row("lu-list-current").contains("runner behind"),
        "{stdout}"
    );

    let filtered = run_list(&["--runner-behind"], "session-list-runner-behind").await?;
    let filtered_stdout = String::from_utf8_lossy(&filtered.stdout).into_owned();
    assert!(filtered.status.success(), "{filtered_stdout}");
    let ids: Vec<&str> =
        filtered_stdout.lines().filter_map(|line| line.split('\t').next()).collect();
    assert_eq!(ids, ["lu-list-behind"], "{filtered_stdout}");

    // Not asserting the runners' exits (issue
    // 2026-11-05-hot-upgrade-m3-runners-do-not-exit-after-their-stop-file);
    // the drop guards signal them and the daemon.
    drop(behind);
    drop(current);
    daemon.stop().await;
    Ok(())
}

/// `ah upgrade apply`'s daemon step (`specs/Live-Upgrades.md` § CLI, step
/// (1)) against a real daemon: with no daemon it hands nothing over; a daemon
/// older than the installed version is handed over by repeating the
/// activation the current pointer records, runtime pin included, and a
/// daemon the activation finds already on the installed version is kept.
// The activation's overlapping hand-over: not on macOS, where activation
// hands over in place (operator decision 2026-11-20; tests/daemon_exec_in_place.rs).
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn upgrade_apply_hands_an_older_daemon_over_to_the_installed_version() -> Result<()> {
    let test_name = "upgrade_apply_hands_an_older_daemon_over_to_the_installed_version";
    let env = M3Env::new(test_name)?;
    std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;

    let store = ActivationStore::open(&env.activation_store)?;
    let version_n = VersionId::new("N")?;
    let version_np1 = VersionId::new("N-plus-1-apply")?;
    let root_n = stage_activation_payload(&store, &version_n)?;
    let root_np1 = stage_activation_payload_with_daemon(&store, &version_np1, &env.ah_bin)?;
    drop(store);
    let runtime_pin = env.root.join("gcroots").join("daemon");
    std::fs::create_dir_all(runtime_pin.parent().expect("pin has a parent"))?;

    let run = |args: Vec<std::ffi::OsString>, label: &'static str| {
        let mut cmd = env.command();
        cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        let evidence_dir = env.evidence_dir.clone();
        async move {
            let output = cmd.output().await.with_context(|| format!("running {label}"))?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stdout.log")),
                &output.stdout,
            )?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stderr.log")),
                &output.stderr,
            )?;
            anyhow::Ok(output)
        }
    };
    let apply = |label: &'static str| run(vec!["upgrade".into(), "apply".into()], label);

    // The installed version is N+1, activated while no daemon ran: the
    // activation only publishes the pointer, with what repeats it.
    let activation = run(
        [
            "server",
            "activate-installed-version",
            "--storage-mode",
            "managed",
            "--version-id",
            version_np1.as_str(),
            "--runtime-channel",
            "native-linux",
        ]
        .into_iter()
        .map(Into::into)
        .chain([
            "--installed-version-dir".into(),
            root_np1.clone().into_os_string(),
            "--activation-store".into(),
            env.activation_store.clone().into_os_string(),
            "--pid-file".into(),
            env.pid_file.clone().into_os_string(),
            "--runtime-pin".into(),
            runtime_pin.clone().into_os_string(),
        ])
        .collect(),
        "activation-without-daemon",
    )
    .await?;
    assert!(
        activation.status.success(),
        "{}",
        String::from_utf8_lossy(&activation.stderr)
    );
    let current: Value =
        serde_json::from_slice(&std::fs::read(env.activation_store.join("current.json"))?)?;
    assert_eq!(
        current["metadata"]["runtime_pin"],
        json!(runtime_pin),
        "the activation records its pin: {current:#}"
    );

    let idle = apply("apply-no-daemon").await?;
    let idle_stdout = String::from_utf8_lossy(&idle.stdout).into_owned();
    assert!(idle.status.success(), "{idle_stdout}");
    assert!(
        idle_stdout.starts_with("daemon\tnot running"),
        "{idle_stdout}"
    );
    assert!(
        idle_stdout.ends_with(
            "viewers\tnot available in this build\nagents\tnot judged (no daemon runs)\n"
        ),
        "{idle_stdout}"
    );
    assert!(!env.pid_file.exists(), "ah upgrade apply started a daemon");

    // A daemon of the older build N starts anyway (an old client started it).
    let identity_n = format!("N|bin:{}:1:2:3:4:5", root_n.join("bin/ah").display());
    let mut daemon_n = spawn_daemon(&env, &identity_n, None, None, None)?;
    let pid_n = wait_for_pid(&env, &identity_n, None).await?;

    // Run as from inside a session: the successor starts outside it, with
    // none of its command-trace or session variables
    // (`specs/Live-Upgrades.md` § Running an older build; the rollback to an
    // older build starts through the same spawn).
    let session_shim_env = [
        // Empty: a preload variable is withheld whatever it names.
        ("LD_PRELOAD", ""),
        ("AH_CMDTRACE_SOCKET", "/nonexistent/cmdtrace.sock"),
        ("AH_CMDTRACE_LOG", "0"),
        ("STACKABLE_HOOKS_LOG", "0"),
        ("AH_SESSION_ID", "lu-inside-a-session"),
        ("AH_RECORDER_IPC_SOCKET", "/nonexistent/recorder.sock"),
        ("AH_RUNNER_AGENT_FILE", "/nonexistent/s.agent.json"),
        ("AH_DAEMON_SPAWN_SOCKET", "/nonexistent/spawn.sock"),
        ("AH_NOTIFICATION_SOCKET", "/nonexistent/notify.sock"),
        ("AH_BRANCH_ID", "lu-outer-branch"),
    ];
    let handed = {
        let mut cmd = env.command();
        cmd.args(["upgrade", "apply"])
            .envs(session_shim_env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = cmd.output().await.context("running ah upgrade apply")?;
        std::fs::write(
            env.evidence_dir.join("apply-older-daemon.stdout.log"),
            &output.stdout,
        )?;
        std::fs::write(
            env.evidence_dir.join("apply-older-daemon.stderr.log"),
            &output.stderr,
        )?;
        output
    };
    let handed_stdout = String::from_utf8_lossy(&handed.stdout).into_owned();
    assert!(
        handed.status.success(),
        "{handed_stdout}; stderr: {}; evidence: {}",
        String::from_utf8_lossy(&handed.stderr),
        env.evidence_dir.display()
    );
    tokio::time::timeout(Duration::from_secs(5), daemon_n.child.wait())
        .await
        .context("the older daemon did not exit after the hand-over")??;
    let successor_identity = ah_cli::daemon::payload_version_for_executable(&env.ah_bin);
    let successor = wait_for_pid(&env, &successor_identity, Some(pid_n.pid)).await?;
    assert_ne!(successor.pid, pid_n.pid);
    assert_eq!(
        handed_stdout.lines().next(),
        Some(
            format!(
                "daemon\thanded over to {} (pid {} -> {})",
                root_np1.display(),
                pid_n.pid,
                successor.pid
            )
            .as_str()
        ),
        "{handed_stdout}"
    );
    // Step (3) read the successor step (1) handed over to: its PID file
    // advertised the REST endpoint within the wait, and its session list was
    // read. No session runs, so nothing is pending, and `specs/Live-Upgrades.md`
    // § CLI, step (3) ("Until the route is built …"), says: "With no pending
    // session the step prints `agents\tno agent upgrade pending`". A
    // session list that cannot be read would print `not judged (…)`, and a
    // successor that never advertises its endpoint `not available on this
    // daemon (…)`. Both fail here.
    assert_eq!(
        handed_stdout.lines().find(|line| line.starts_with("agents\t")),
        Some("agents\tno agent upgrade pending"),
        "{handed_stdout}"
    );

    // The successor runs with the pin the activation recorded, and with none
    // of the session variables the activation ran with.
    let environ = std::fs::read(format!("/proc/{}/environ", successor.pid))?;
    for (key, _) in session_shim_env {
        let prefix = format!("{key}=");
        assert!(
            !environ
                .split(|byte| *byte == 0)
                .any(|entry| entry.starts_with(prefix.as_bytes())),
            "the successor inherited {key}"
        );
    }
    let pin_entry = format!("AH_RUNTIME_GC_ROOT={}", runtime_pin.display());
    assert!(
        environ.split(|byte| *byte == 0).any(|entry| entry == pin_entry.as_bytes()),
        "the successor runs with the recorded pin {pin_entry}"
    );

    // Its identity names the test build's executable, which the installed
    // daemon executable links to from outside the root: the plan hands it
    // over, and the activation finds it already on that executable and keeps
    // it, so a second apply restarts nothing.
    let again = apply("apply-again").await?;
    let again_stdout = String::from_utf8_lossy(&again.stdout).into_owned();
    assert!(again.status.success(), "{again_stdout}");
    assert_eq!(
        again_stdout.lines().next(),
        Some(
            format!(
                "daemon\tcurrent (pid {}, kept by the activation)",
                successor.pid
            )
            .as_str()
        ),
        "{again_stdout}"
    );
    assert_eq!(read_pid_file(&env.pid_file)?.pid, successor.pid);

    let _ = unsafe { libc::kill(successor.pid as libc::pid_t, libc::SIGTERM) };
    Ok(())
}

/// A pending agent upgrade (`specs/Live-Upgrades.md` § Detecting a pending
/// upgrade, § Display) against a real daemon and runner: the session's
/// runner names its agent file in the runners directory, the launch's record
/// names the file a profile link resolved to, and once the link names a
/// newer build the daemon's row reads `pending agent ?→?` (judged without
/// running the new build; the session reported no version), `ah session
/// list --upgrade-pending` lists it, and `ah upgrade status` probes the new
/// version, `pending agent ?→2.1.320`, under the default policy. The file
/// still being the recorded one reads as no upgrade in the unit tests
/// (`ah_agents::agent_record`, `upgrade_cmd`).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn upgrade_status_reports_a_pending_agent_upgrade() -> Result<()> {
    let test_name = "upgrade_status_reports_a_pending_agent_upgrade";
    let env = M3Env::new(test_name)?;
    std::fs::write(env.evidence_dir.join("test-name.txt"), test_name)?;

    let daemon = spawn_daemon(&env, "pending-agent", None, None, None)?;
    wait_for_pid(&env, "pending-agent", None).await?;
    let runner = spawn_runner(&env, "lu-pending-agent", "pending-agent")?;
    wait_for_events(&env, "lu-pending-agent", 1).await?;

    // The launch's record: the agent a profile link resolved to.
    let home = env.root.join("home");
    let profile_bin = env.root.join("profile-bin");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&profile_bin)?;
    let old = env.root.join("store-claude-old");
    let new = env.root.join("store-claude-new");
    ah_test_process_tree::write_executable(&old, "#!/bin/sh\necho '2.1.312 (Claude Code)'\n")?;
    // The new build leaves a mark when run: the daemon's recheck must not
    // run it (`specs/Live-Upgrades.md` § Detecting a pending upgrade, the
    // security requirement); `ah upgrade status` does, to probe its version.
    let ran = env.root.join("new-build-ran");
    ah_test_process_tree::write_executable(
        &new,
        format!(
            "#!/bin/sh\necho ran >> '{}'\necho '2.1.320 (Claude Code)'\n",
            ran.display()
        ),
    )?;
    let link = profile_bin.join("claude");
    std::os::unix::fs::symlink(&old, &link)?;
    let record = ah_agents::agent_record::AgentRecord::resolve(
        ah_domain_types::AgentSoftware::Claude,
        ah_agents::agent_record::ResolutionInputs {
            override_value: None,
            home: Some(home.clone()),
            path: Some(profile_bin.clone().into_os_string()),
        },
        None,
    )
    .context("a record of the old build")?;
    let agent_file = env.runtime_dir.join("runners").join("lu-pending-agent.agent.json");
    assert!(
        agent_file.parent().is_some_and(Path::is_dir),
        "the runner settled its runners directory"
    );
    record.write(&agent_file)?;

    // A newer build behind the same profile link, before anything lists the
    // session: the daemon keeps a judgement for 10 minutes, so the first one
    // it makes is the one this test reads.
    std::fs::remove_file(&link)?;
    std::os::unix::fs::symlink(&new, &link)?;

    let run = |args: &'static [&'static str], label: &'static str| {
        let mut cmd = env.command();
        cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        let evidence_dir = env.evidence_dir.clone();
        async move {
            let output = cmd.output().await.with_context(|| format!("running {label}"))?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stdout.log")),
                &output.stdout,
            )?;
            std::fs::write(
                evidence_dir.join(format!("{label}.stderr.log")),
                &output.stderr,
            )?;
            anyhow::Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
    };
    let row = |stdout: &str| {
        stdout
            .lines()
            .find(|line| line.starts_with("lu-pending-agent\t"))
            .map(str::to_string)
    };

    // The daemon's row: pending, judged without running the new build, so
    // with no new version (and the test session reported none).
    let deadline = Instant::now() + Duration::from_secs(20);
    let listed = loop {
        let stdout = run(&["session", "list", "--status", "running"], "session-list").await?;
        if let Some(row) = row(&stdout) {
            break row;
        }
        if Instant::now() >= deadline {
            bail!("the session was never listed: {stdout}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert!(
        listed.starts_with("lu-pending-agent\trunning\tpending agent ?→?"),
        "{listed}"
    );
    let filtered = run(
        &["session", "list", "--upgrade-pending"],
        "session-list-pending",
    )
    .await?;
    let ids: Vec<&str> = filtered.lines().filter_map(|line| line.split('\t').next()).collect();
    assert_eq!(ids, ["lu-pending-agent"], "{filtered}");
    assert!(!ran.exists(), "the daemon's recheck ran the new build");

    // `ah upgrade status` probes the new build for its version.
    let status = run(&["upgrade", "status"], "upgrade-status").await?;
    let status_row = row(&status).context("the session is listed")?;
    assert!(
        status_row.ends_with("\tnew-sessions\tpending agent ?→2.1.320"),
        "{status_row}"
    );
    assert!(ran.exists(), "ah upgrade status probes the new build");

    drop(runner);
    daemon.stop().await;
    Ok(())
}
