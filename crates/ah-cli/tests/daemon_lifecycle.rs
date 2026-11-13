// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah daemon serve` / `ah daemon status` (M2).
//!
//! These tests run the daemon in-process by `tokio::spawn`-ing
//! `ServeArgs::run` directly — equivalent to the `AH_DAEMON_INPROC=1`
//! shortcut described in the M2 spec but going one level deeper, so we
//! don't depend on a separate spawn helper that doesn't exist yet
//! (M3's job). Per-test temp dirs supply explicit `pid_file` and
//! `control_sock` overrides so concurrent test processes never collide
//! with each other or with a real daemon installation.
//!
//! Acceptance coverage map:
//! - B1 — `pid_file_is_atomic_and_well_formed`
//! - B2 — `pid_file_is_atomic_and_well_formed`
//! - B3 — `control_socket_has_0600_permissions`
//! - B4 — `idle_timeout_exit_cleans_pid_and_socket`
//! - B5 — `sigterm_triggers_graceful_shutdown`
//! - B6 — `stale_pid_file_is_replaced` and `live_pid_file_is_rejected`
//! - B7 — `status_reports_running_then_not_running`

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_cli::daemon::{
    self, DaemonPidFile, ServeArgs, StatusOutcome, compute_status, render_status,
    write_pid_file_atomic,
};
use tokio::task::JoinError;
use tokio::time::Instant;

const DAEMON_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

struct TestEnv {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        // SC29 (AF 3.1): isolate AH_HOME per test so the in-process
        // daemon opens a FRESH state DB inside this tempdir rather than
        // the user-wide `~/.local/state/agent-harbor/<worktree>/state.db`.
        // On a dev box that shared DB can carry a migration that was
        // modified after it was applied, which fails the daemon's
        // migration check at startup ("migration … was previously
        // applied but has been modified", SC16 Caveat 1.1) — the daemon
        // then never writes its PID file and every lifecycle assertion
        // times out. nextest runs each test in its own process, so this
        // process-global env var does not race with sibling tests.
        let ah_home = tmp.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).expect("create AH_HOME");
        std::env::set_var("AH_HOME", &ah_home);
        std::env::set_var("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"));
        // The daemon's enrollment reconciler keeps its registry under
        // `$XDG_STATE_HOME/agent-harbor/enrollment-daemon` (else
        // `~/.local/state/…`), which `AH_HOME` does not move: a daemon that
        // lived long enough to reconcile wrote it into the developer's profile.
        let state_home = tmp.path().join("xdg-state");
        std::fs::create_dir_all(&state_home).expect("create XDG_STATE_HOME");
        std::env::set_var("XDG_STATE_HOME", &state_home);
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        Self {
            _tmp: tmp,
            pid_file,
            control_sock,
        }
    }

    fn serve_args(&self, idle_timeout: u64) -> ServeArgs {
        ServeArgs {
            idle_timeout: Some(idle_timeout),
            daemon_child: false,
            pid_file: Some(self.pid_file.clone()),
            control_sock: Some(self.control_sock.clone()),
            rest_host: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            rest_port: None,
            no_rest: true,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: None,
            no_recording: true,
            recordings_dir: None,
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        }
    }
}

fn format_daemon_exit(result: Result<anyhow::Result<()>, JoinError>) -> String {
    match result {
        Ok(Ok(())) => "daemon returned Ok(())".to_string(),
        Ok(Err(err)) => format!("daemon returned error: {err:#}"),
        Err(err) => format!("daemon task join error: {err}"),
    }
}

async fn wait_for_path_or_daemon_exit(
    path: &Path,
    timeout: Duration,
    handle: &mut tokio::task::JoinHandle<anyhow::Result<()>>,
    label: &str,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        match tokio::time::timeout(Duration::from_millis(20), &mut *handle).await {
            Ok(result) => {
                return Err(format!(
                    "{label} did not appear because {}",
                    format_daemon_exit(result)
                ));
            }
            Err(_elapsed) => {}
        }
    }
    Err(format!(
        "{label} did not appear within {:?}: {}",
        timeout,
        path.display()
    ))
}

async fn wait_for_pid_file_owned_by_current_process(
    path: &Path,
    timeout: Duration,
    handle: &mut tokio::task::JoinHandle<anyhow::Result<()>>,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut last_observed = None;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            last_observed = Some(raw.clone());
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.pid == std::process::id() {
                    return Ok(());
                }
            }
        }
        match tokio::time::timeout(Duration::from_millis(20), &mut *handle).await {
            Ok(result) => {
                return Err(format!(
                    "PID file was not replaced because {}",
                    format_daemon_exit(result)
                ));
            }
            Err(_elapsed) => {}
        }
    }
    Err(format!(
        "PID file should be replaced with the running daemon's PID; last observed: {:?}",
        last_observed
    ))
}

// Only the unix-only SIGTERM test asserts on socket-file removal; everywhere
// else "gone" is asked of the endpoint, not of a path.
#[cfg(unix)]
async fn wait_for_path_gone(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Whether the daemon's control endpoint is currently accepting connections.
///
/// The two platforms answer this differently and a path check only works on
/// one of them: a Unix domain socket is a filesystem entry, whereas the
/// Windows control endpoint is a named pipe with no file at the configured
/// path. Asking `ah-ipc` to connect is the question both transports actually
/// answer, and it is a stronger check than `exists()` on either — a stale
/// socket file left by a crashed daemon exists but does not accept.
async fn control_endpoint_is_live(path: &Path) -> bool {
    ah_ipc::connect(path).await.is_ok()
}

/// Wait until the control endpoint accepts, or the daemon dies trying.
async fn wait_for_control_endpoint(
    path: &Path,
    timeout: Duration,
    handle: &mut tokio::task::JoinHandle<anyhow::Result<()>>,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if control_endpoint_is_live(path).await {
            return Ok(());
        }
        if handle.is_finished() {
            let result = handle.await;
            return Err(format!(
                "daemon exited before binding its control endpoint: {}",
                format_daemon_exit(result)
            ));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err(format!(
        "control endpoint {} did not accept within {timeout:?}",
        path.display()
    ))
}

/// Wait until the control endpoint stops accepting.
async fn wait_for_control_endpoint_gone(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !control_endpoint_is_live(path).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// B1 + B2: PID file is written atomically with the documented shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn pid_file_is_atomic_and_well_formed() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args(60);

    let mut handle = tokio::spawn(args.run());

    wait_for_path_or_daemon_exit(
        &env.pid_file,
        DAEMON_STARTUP_TIMEOUT,
        &mut handle,
        "PID file",
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));

    let raw = std::fs::read_to_string(&env.pid_file).expect("read PID file");
    let parsed: DaemonPidFile = serde_json::from_str(&raw).expect("parse PID file");
    assert_eq!(parsed.pid, std::process::id());
    // The PID file's `version` is the payload identity every strict client
    // compares with its own (f54d688f2c, `specs/Live-Upgrades.md` § Daemon
    // identity), not the bare crate version: this daemon runs in-process, so
    // it is the identity `own_payload_version` computes in this process.
    assert_eq!(parsed.version, daemon::own_payload_version());
    assert!(
        parsed.version.starts_with(env!("CARGO_PKG_VERSION")),
        "the identity starts with this build's version: {}",
        parsed.version
    );
    assert!(
        chrono::DateTime::parse_from_rfc3339(&parsed.started_at).is_ok(),
        "started_at must be RFC 3339, got: {}",
        parsed.started_at
    );
    assert!(
        parsed.control_sock.is_absolute(),
        "control_sock must be absolute, got: {}",
        parsed.control_sock.display()
    );
    assert_eq!(parsed.control_sock, env.control_sock);

    // No `.tmp` file should be left over after the atomic rename.
    let tmp = env.pid_file.with_extension("pid.tmp");
    assert!(!tmp.exists(), "tmp PID file should be cleaned up");

    handle.abort();
    let _ = handle.await;
    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// B3: control socket bound at 0o600.
// B3 is unix-only by construction: the Windows control endpoint is a named
// pipe, which carries a security descriptor rather than a mode bit.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn control_socket_has_0600_permissions() {
    let _env = env_snapshot::EnvSnapshot::take();
    use std::os::unix::fs::PermissionsExt;
    let env = TestEnv::new();
    let args = env.serve_args(60);
    let mut handle = tokio::spawn(args.run());

    wait_for_path_or_daemon_exit(
        &env.control_sock,
        DAEMON_STARTUP_TIMEOUT,
        &mut handle,
        "control socket",
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));

    let meta = std::fs::metadata(&env.control_sock).expect("stat sock");
    let mode = meta.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "expected 0o600, got 0o{:o}", mode);

    handle.abort();
    let _ = handle.await;
    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// B4: idle timeout exit removes PID file and socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn idle_timeout_exit_cleans_pid_and_socket() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args(1);

    let mut handle = tokio::spawn(args.run());

    // Daemon must come up.
    wait_for_path_or_daemon_exit(
        &env.pid_file,
        DAEMON_STARTUP_TIMEOUT,
        &mut handle,
        "PID file",
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    wait_for_control_endpoint(&env.control_sock, DAEMON_STARTUP_TIMEOUT, &mut handle)
        .await
        .unwrap_or_else(|err| panic!("{err}"));

    // Now wait for the daemon to exit on its own.
    let idle_started = Instant::now();
    let res = tokio::time::timeout(Duration::from_millis(2500), handle)
        .await
        .expect("daemon should exit on idle timeout")
        .expect("join handle");
    res.expect("daemon returned error");

    let elapsed = idle_started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900),
        "elapsed {:?} should be at least the idle window",
        elapsed
    );
    assert!(
        elapsed < Duration::from_millis(2500),
        "elapsed {:?} should not extend much beyond the idle window",
        elapsed
    );

    assert!(
        !env.pid_file.exists(),
        "PID file should be removed: {}",
        env.pid_file.display()
    );
    // The endpoint must stop accepting, which is the property that matters on
    // both platforms. On unix the socket file is also unlinked; on Windows the
    // named pipe simply ceases to exist when its last instance is dropped.
    assert!(
        wait_for_control_endpoint_gone(&env.control_sock, Duration::from_secs(2)).await,
        "control endpoint should stop accepting: {}",
        env.control_sock.display()
    );
    #[cfg(unix)]
    assert!(
        !env.control_sock.exists(),
        "socket file should be unlinked: {}",
        env.control_sock.display()
    );
}

/// B5: SIGTERM triggers graceful shutdown ≤6 s and cleans up state.
///
/// The daemon runs in this same process; we send `SIGTERM` to ourselves to
/// trigger the in-process signal handler. nextest runs each test in its
/// own process, so SIGTERM cannot leak into other tests.
// B5 is unix-only: Windows has no SIGTERM. The Windows equivalents (the
// console control events) are covered by `ShutdownSignals` in the runtime.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn sigterm_triggers_graceful_shutdown() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args(60);

    let mut handle = tokio::spawn(args.run());

    wait_for_path_or_daemon_exit(
        &env.pid_file,
        DAEMON_STARTUP_TIMEOUT,
        &mut handle,
        "PID file",
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    wait_for_path_or_daemon_exit(
        &env.control_sock,
        DAEMON_STARTUP_TIMEOUT,
        &mut handle,
        "control socket",
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));

    // Send SIGTERM to ourselves; the daemon's tokio signal handler picks
    // it up and triggers the graceful-shutdown branch.
    // Measure the shutdown SLA from delivery of the signal. Daemon startup is
    // guarded by its own timeout above and can be delayed independently under
    // full-suite load.
    let shutdown_started = Instant::now();
    let rc = unsafe { libc::kill(std::process::id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(
        rc,
        0,
        "kill(SIGTERM) failed: {}",
        std::io::Error::last_os_error()
    );

    let res = tokio::time::timeout(Duration::from_secs(6), handle)
        .await
        .expect("daemon should exit within 6s of SIGTERM")
        .expect("join handle");
    res.expect("daemon returned error");

    let elapsed = shutdown_started.elapsed();
    assert!(
        elapsed < Duration::from_secs(6),
        "shutdown elapsed {:?} should be ≤6s",
        elapsed
    );

    assert!(
        wait_for_path_gone(&env.pid_file, Duration::from_millis(500)).await,
        "PID file should be removed after SIGTERM"
    );
    assert!(
        wait_for_path_gone(&env.control_sock, Duration::from_millis(500)).await,
        "socket should be removed after SIGTERM"
    );
}

/// B6 (a): A pre-existing PID file pointing at a live PID makes startup fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn live_pid_file_is_rejected() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    // A PID that is definitely alive. This used to be hardcoded to 1 ("init —
    // guaranteed alive on every Unix box"), which on Windows is not a running
    // process at all: the liveness probe answered "dead", the daemon treated
    // the seeded file as stale, and started anyway — so the test proved
    // nothing about the rejection path there. Our own PID is alive on both.
    let live_pid = std::process::id();
    std::fs::create_dir_all(env.pid_file.parent().unwrap()).unwrap();
    let bogus = DaemonPidFile {
        pid: live_pid,
        version: "0.0.0-test".into(),
        started_at: chrono::Utc::now().to_rfc3339(),
        control_sock: env.control_sock.clone(),
        rest: None,
        fleet: None,
        acp_sock: None,
        task_manager_sock: None,
        database: None,
        build: None,
        commit: None,
        log_file: None,
    };
    write_pid_file_atomic(&env.pid_file, &bogus).expect("seed PID file");

    let args = env.serve_args(60);
    let res = tokio::time::timeout(Duration::from_secs(2), args.run())
        .await
        .expect("serve should fail fast");
    let err = res.expect_err("serve must reject when daemon is already running");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("already running"),
        "expected 'already running' in error, got: {msg}"
    );

    // The pre-seeded PID file must remain untouched — a refused start must not
    // clobber the record of the daemon it deferred to.
    let raw = std::fs::read_to_string(&env.pid_file).expect("PID file still present");
    let parsed: DaemonPidFile = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.pid, live_pid);
    assert_eq!(parsed.version, "0.0.0-test");
}

/// B6 (b): A pre-existing PID file with a dead PID is unlinked, daemon
/// starts, and writes its own PID file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn stale_pid_file_is_replaced() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    std::fs::create_dir_all(env.pid_file.parent().unwrap()).unwrap();
    // Use a PID that's almost certainly not alive. `kill(2)` rejects
    // out-of-range PIDs with ESRCH, which our liveness check treats as
    // "not alive".
    let stale = DaemonPidFile {
        pid: u32::MAX - 1,
        version: "0.0.0-test".into(),
        started_at: chrono::Utc::now().to_rfc3339(),
        control_sock: env.control_sock.clone(),
        rest: None,
        fleet: None,
        acp_sock: None,
        task_manager_sock: None,
        database: None,
        build: None,
        commit: None,
        log_file: None,
    };
    write_pid_file_atomic(&env.pid_file, &stale).expect("seed stale PID file");

    let args = env.serve_args(60);
    let mut handle = tokio::spawn(args.run());

    // Wait for the daemon to overwrite the PID file with its own.
    wait_for_pid_file_owned_by_current_process(&env.pid_file, DAEMON_STARTUP_TIMEOUT, &mut handle)
        .await
        .unwrap_or_else(|err| panic!("{err}"));

    handle.abort();
    let _ = handle.await;
    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// B7: `compute_status` + `render_status` distinguish running vs. not running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn status_reports_running_then_not_running() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args(60);

    // not running before serve.
    let outcome = compute_status(&env.pid_file);
    assert!(matches!(outcome, StatusOutcome::NotRunning(_)));
    let (text, exit) = render_status(&outcome);
    assert!(text.starts_with("not running\n"), "unexpected: {text}");
    assert_eq!(exit, 1);

    let mut handle = tokio::spawn(args.run());
    wait_for_path_or_daemon_exit(
        &env.pid_file,
        DAEMON_STARTUP_TIMEOUT,
        &mut handle,
        "PID file",
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));

    let outcome = compute_status(&env.pid_file);
    let (text, exit) = render_status(&outcome);
    assert!(text.starts_with("running\n"), "unexpected: {text}");
    assert!(text.contains(&format!("pid={}", std::process::id())));
    assert!(text.contains(&format!("control_sock={}", env.control_sock.display())));
    assert!(text.contains("uptime="));
    assert_eq!(exit, 0);

    handle.abort();
    let _ = handle.await;
    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;

    // After cleanup, status should report not running again.
    let outcome = compute_status(&env.pid_file);
    assert!(matches!(outcome, StatusOutcome::NotRunning(_)));
}

/// Sanity-check that `daemon::resolve_pid_file_path` honors the env var.
#[test]
#[serial_test::serial(env)]
fn env_var_overrides_pid_file_path() {
    let _env = env_snapshot::EnvSnapshot::take();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("custom.pid");
    let prev = std::env::var("AH_DAEMON_PID_FILE").ok();
    std::env::set_var("AH_DAEMON_PID_FILE", &target);
    let resolved = daemon::resolve_pid_file_path(None);
    assert_eq!(resolved, target);
    match prev {
        Some(v) => std::env::set_var("AH_DAEMON_PID_FILE", v),
        None => std::env::remove_var("AH_DAEMON_PID_FILE"),
    }
}
