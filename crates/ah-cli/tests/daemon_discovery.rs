// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the M3 CLI discovery + auto-spawn helper
//! (`ah_server::client::ensure_daemon_running`).
//!
//! Each test uses [`ensure_daemon_running_for_tests`] with an in-process
//! protocol peer that binds a real `ah_ipc` listener and publishes a real
//! atomic PID file. Full daemon startup is covered by `daemon_lifecycle`;
//! keeping this suite at the discovery-protocol boundary makes its strict
//! timing assertions independent of SQLite migration load. Per-test temp dirs
//! supply the PID-file and control-socket paths so concurrent test processes
//! never collide with each other or with a real daemon.
//!
//! Acceptance coverage map:
//! - C1 — `cold_spawns_daemon_and_returns_stream`
//! - C2 — `warm_returns_stream_without_spawning`
//! - C3 — `stale_pid_replaces_file_and_spawns`
//! - C4 — `stale_socket_with_dead_pid_respawns`
//! - C5 — satisfied by the file existing with C1–C4
//! - Honesty — `production_entry_refuses_when_inproc_env_set`
//!
//! This file used to be `#![cfg(unix)]` in its entirety. That was wrong for
//! most of it: discovery, spawn, and connect all go through `ah_ipc`, which is
//! a cross-platform abstraction (Unix domain sockets on POSIX, named pipes on
//! Windows), and the daemon it drives now runs on every platform too. The
//! blanket gate meant none of this ran on the platform where the daemon was
//! actually broken. The gate now sits on the two individual tests whose
//! *premise* is genuinely POSIX — a leftover regular file sitting at the
//! socket path, which only blocks a `bind()` on Unix — and nowhere else.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use std::{fs::File, io::Write as _, sync::Mutex};

use ah_cli::daemon::{DaemonPidFile, write_pid_file_atomic};
use ah_server::client::{
    EnsureDaemonOptions, INPROC_ENV_VAR, ensure_daemon_running, ensure_daemon_running_for_tests,
};
use anyhow::Result;
use tokio::time::Instant;

const COLD_SPAWN_LATENCY_BUDGET: Duration = Duration::from_secs(5);
const COLD_SPAWN_TEST_TIMEOUT: Duration = Duration::from_secs(6);

struct TestEnv {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    log: Arc<DiscoveryFailureLog>,
}

impl TestEnv {
    fn new(test_name: &str) -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let log = Arc::new(DiscoveryFailureLog::new(test_name));
        log.record(format!(
            "pid_file={} control_sock={}",
            pid_file.display(),
            control_sock.display()
        ));
        Self {
            _tmp: tmp,
            pid_file,
            control_sock,
            log,
        }
    }

    fn opts(&self) -> EnsureDaemonOptions {
        EnsureDaemonOptions {
            pid_file_path: self.pid_file.clone(),
            control_sock_path: self.control_sock.clone(),
            // The in-process spawner ignores spawn_args; production refuses
            // empty argv. We populate a placeholder so a future test that
            // accidentally drops the `_for_tests` suffix surfaces the
            // correct error rather than panicking on empty argv.
            spawn_args: vec!["unused-by-tests".into()],
            spawn_env: Vec::new(),
            expected_version: None,
            version_match: ah_server::client::PayloadVersionMatch::Exact,
            overall_timeout: COLD_SPAWN_LATENCY_BUDGET,
        }
    }
}

struct DiscoveryFailureLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl DiscoveryFailureLog {
    fn new(test_name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-daemon-discovery-{test_name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create daemon discovery test log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = self.file.lock().expect("discovery log mutex poisoned");
        writeln!(file, "{}", message.as_ref()).expect("write daemon discovery test log");
        file.flush().expect("flush daemon discovery test log");
    }
}

impl Drop for DiscoveryFailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Spawn a protocol-faithful daemon peer, incrementing `counter` so callers can
/// distinguish "daemon was started" from "discovery short-circuited".
///
/// The production daemon binds its listeners before atomically publishing the
/// PID file. This peer preserves that ordering and accepts real IPC
/// connections, while deliberately omitting unrelated database/REST startup.
fn make_daemon_closure(
    counter: Arc<AtomicUsize>,
    log: Arc<DiscoveryFailureLog>,
) -> impl FnOnce(
    EnsureDaemonOptions,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'static>>
+ Send
+ 'static {
    move |opts| {
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            log.record("spawn invoked");
            if let Some(parent) = opts.control_sock_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
            log.record("control endpoint bound");
            write_pid_file_atomic(
                &opts.pid_file_path,
                &DaemonPidFile {
                    pid: std::process::id(),
                    version: "discovery-test".into(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    control_sock: opts.control_sock_path,
                    rest: None,
                    fleet: None,
                    acp_sock: None,
                    task_manager_sock: None,
                    database: None,
                    build: None,
                    commit: None,
                    log_file: None,
                },
            )?;
            log.record("PID file published");

            while let Ok(stream) = listener.accept().await {
                log.record("control connection accepted");
                hold_until_client_closes(stream);
            }
            log.record("control accept loop ended");
            Ok(())
        })
    }
}

/// Keep an accepted control connection open until the client closes it, the
/// way the real daemon serves a connection.
///
/// Dropping the stream on accept is NOT protocol-faithful, and it made the
/// warm-path tests flaky on macOS: `ah_ipc::connect_trusted` reads the
/// listener's kernel credentials right after `connect()` returns, and Darwin
/// answers `LOCAL_PEERPID` with `ENOTCONN` once the server end is closed
/// (`LOCAL_PEERCRED` still succeeds). Whenever this peer's drop won the race,
/// the client saw "the connection carries no kernel peer credentials" and
/// refused a listener that was in fact trustworthy. Linux keeps `SO_PEERCRED`
/// after the peer closes, which is why the race only showed on macOS. The
/// `LOCAL_PEERPID` handling is in XNU's `uipc_ctloutput`:
/// https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/uipc_usrreq.c
fn hold_until_client_closes(mut stream: ah_ipc::BoxedIpcStream) {
    tokio::spawn(async move {
        let mut sink = tokio::io::sink();
        // EOF (the client dropped its end) or an error both end the hold.
        let _ = tokio::io::copy(&mut stream, &mut sink).await;
    });
}

/// Whether a control-socket endpoint is currently bound by *someone*.
///
/// The transports disagree about what "bound" looks like on disk, so asking
/// the filesystem is only meaningful on Unix. A Windows named pipe lives in
/// NPFS and leaves nothing at the path it was derived from, so the only honest
/// observation there is whether a client can reach it. Both branches answer the
/// same question — "is this endpoint live?" — which is what every caller below
/// actually wants to assert.
async fn control_endpoint_is_live(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.exists()
    }
    #[cfg(windows)]
    {
        // Deliberately NOT `ah_ipc::connect`: that helper retries for five
        // seconds so a caller that genuinely wants the daemon rides out the
        // window where a pipe server is between accept iterations. Here we are
        // asking a yes/no question — and asking it in a pre-condition, where
        // the expected answer is "no" — so a single unretried open is both the
        // correct probe and the difference between an instant assertion and a
        // five-second one.
        use tokio::net::windows::named_pipe::ClientOptions;
        ClientOptions::new().open(ah_ipc::to_pipe_name(path)).is_ok()
    }
}

async fn wait_for_control_endpoint(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if control_endpoint_is_live(path).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

async fn wait_for_pid(path: &Path, expected: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.pid == expected {
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// C1: PID file does not exist → helper spawns the daemon, returns a
/// connected stream promptly, and the PID file ends up on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn cold_spawns_daemon_and_returns_stream() {
    let env = TestEnv::new("cold-spawns-daemon-and-returns-stream");
    let counter = Arc::new(AtomicUsize::new(0));
    let opts = env.opts();

    assert!(!env.pid_file.exists(), "pre-condition: PID file absent");
    assert!(
        !control_endpoint_is_live(&env.control_sock).await,
        "pre-condition: control endpoint not yet bound"
    );

    let started = Instant::now();
    let stream = tokio::time::timeout(
        COLD_SPAWN_TEST_TIMEOUT,
        ensure_daemon_running_for_tests(
            opts,
            make_daemon_closure(counter.clone(), env.log.clone()),
        ),
    )
    .await
    .expect("ensure_daemon_running_for_tests timed out")
    .expect("ensure_daemon_running_for_tests failed");
    let elapsed = started.elapsed();
    env.log.record(format!("discovery completed in {elapsed:?}"));

    assert!(
        elapsed < COLD_SPAWN_LATENCY_BUDGET,
        "cold spawn elapsed {:?} should be < {:?}",
        elapsed,
        COLD_SPAWN_LATENCY_BUDGET
    );
    drop(stream);

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "daemon must be started exactly once"
    );
    assert!(env.pid_file.exists(), "PID file should have appeared");
    assert!(
        control_endpoint_is_live(&env.control_sock).await,
        "control socket should be bound"
    );

    let raw = std::fs::read_to_string(&env.pid_file).unwrap();
    let parsed: DaemonPidFile = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.pid, std::process::id());

    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// C2: a daemon is already running with a live PID file and a connectable
/// socket → helper returns a stream WITHOUT invoking the spawn closure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn warm_returns_stream_without_spawning() {
    let env = TestEnv::new("warm-returns-stream-without-spawning");
    let counter = Arc::new(AtomicUsize::new(0));
    let opts = env.opts();

    let prespawn_counter = counter.clone();
    let prespawn_opts = opts.clone();
    let prespawn_log = env.log.clone();
    let _prespawn_handle = tokio::spawn(async move {
        let _ = make_daemon_closure(prespawn_counter, prespawn_log)(prespawn_opts).await;
    });

    assert!(
        wait_for_pid(&env.pid_file, std::process::id(), Duration::from_secs(2)).await,
        "pre-spawned daemon should have written its PID file"
    );
    assert!(
        wait_for_control_endpoint(&env.control_sock, Duration::from_secs(5)).await,
        "pre-spawned daemon should have bound its socket"
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1, "pre-spawn counted once");

    let stream = tokio::time::timeout(
        Duration::from_secs(2),
        ensure_daemon_running_for_tests(
            opts,
            make_daemon_closure(counter.clone(), env.log.clone()),
        ),
    )
    .await
    .expect("ensure_daemon_running_for_tests timed out")
    .expect("ensure_daemon_running_for_tests failed");
    drop(stream);

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "warm path must not invoke the in-process spawn closure"
    );

    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// C3: PID file points at a guaranteed-dead PID → helper unlinks it and
/// spawns a new daemon (counter increments to 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn stale_pid_replaces_file_and_spawns() {
    let env = TestEnv::new("stale-pid-replaces-file-and-spawns");
    let counter = Arc::new(AtomicUsize::new(0));
    let opts = env.opts();

    std::fs::create_dir_all(env.pid_file.parent().unwrap()).unwrap();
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

    let stream = tokio::time::timeout(
        Duration::from_secs(2),
        ensure_daemon_running_for_tests(
            opts,
            make_daemon_closure(counter.clone(), env.log.clone()),
        ),
    )
    .await
    .expect("ensure_daemon_running_for_tests timed out")
    .expect("ensure_daemon_running_for_tests failed");
    drop(stream);

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "stale-PID path must spawn once"
    );

    let raw = std::fs::read_to_string(&env.pid_file).expect("PID file must be present");
    let parsed: DaemonPidFile = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        parsed.pid,
        std::process::id(),
        "PID file should be replaced with the in-process daemon's PID"
    );

    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// C4: PID file points at a (test-process) live PID but the control
/// socket is gone — i.e. a previous daemon left its PID file behind and
/// the socket has since been cleaned up. The helper's `connect` call
/// returns `ENOENT`, which the stale-socket branch must handle by
/// unlinking the PID file and respawning. We also exercise the dead-PID
/// + leftover-socket-file trick from the M3 spec by including the
/// leftover stub at the control-socket path; the cleanup must replace
/// both with fresh, valid state.
///
/// POSIX-only by premise, not by accident: the hazard being tested is a stale
/// *inode* at the bind path, which is a property of `AF_UNIX` addressing. A
/// Windows named pipe is not addressed through the filesystem, so no file at
/// that path can ever block the bind and there is nothing here to reproduce.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn stale_socket_respawns_with_fresh_state() {
    let env = TestEnv::new("stale-socket-respawns-with-fresh-state");
    let counter = Arc::new(AtomicUsize::new(0));
    let opts = env.opts();

    std::fs::create_dir_all(env.pid_file.parent().unwrap()).unwrap();
    // Dead PID + leftover stub file at the socket path. The dead-PID
    // branch fires, `cleanup_stale` unlinks both, then the spawn closure
    // runs.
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
    std::fs::write(&env.control_sock, b"leftover-socket-stub").expect("seed leftover socket file");

    let stream = tokio::time::timeout(
        Duration::from_secs(2),
        ensure_daemon_running_for_tests(
            opts,
            make_daemon_closure(counter.clone(), env.log.clone()),
        ),
    )
    .await
    .expect("ensure_daemon_running_for_tests timed out")
    .expect("ensure_daemon_running_for_tests failed");
    drop(stream);

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "stale state must respawn once"
    );

    let raw = std::fs::read_to_string(&env.pid_file).expect("PID file must be present");
    let parsed: DaemonPidFile = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.pid, std::process::id());

    let meta = std::fs::metadata(&env.control_sock).expect("socket should exist");
    use std::os::unix::fs::FileTypeExt;
    assert!(
        meta.file_type().is_socket(),
        "after respawn, control_sock should be a real UDS, not the leftover stub"
    );

    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// C4 variant: PID is alive (the test process itself) but the control
/// socket file is missing entirely. The connect call returns `ENOENT`,
/// the helper unlinks the PID file and respawns. This directly exercises
/// the stale-socket retry branch in `forward_uds`-style logic.
///
/// POSIX-only for the same reason as the test above, plus one of its own: it
/// asserts that `cleanup_stale` UNLINKED both discovery paths before the
/// respawn, and on Windows the control-socket path is never a file, so that
/// assertion would be vacuously true and would stop testing anything.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn live_pid_missing_socket_triggers_respawn() {
    let env = TestEnv::new("live-pid-missing-socket-triggers-respawn");
    let counter = Arc::new(AtomicUsize::new(0));
    let cleanup_observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let respawn_timeout = Duration::from_secs(10);
    let mut opts = env.opts();
    opts.overall_timeout = respawn_timeout;

    std::fs::create_dir_all(env.pid_file.parent().unwrap()).unwrap();
    // Live PID (this test process) → liveness probe returns true → helper
    // proceeds to connect → ENOENT → stale-socket branch.
    let live_but_orphan = DaemonPidFile {
        pid: std::process::id(),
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
    write_pid_file_atomic(&env.pid_file, &live_but_orphan).expect("seed live-but-orphan PID");

    let counter_for_spawner = counter.clone();
    let cleanup_observed_for_spawner = cleanup_observed.clone();
    let log = env.log.clone();
    let stream = tokio::time::timeout(
        respawn_timeout,
        ensure_daemon_running_for_tests(opts, move |opts| {
            Box::pin(async move {
                counter_for_spawner.fetch_add(1, Ordering::SeqCst);
                log.record("replacement spawn invoked");
                cleanup_observed_for_spawner.store(
                    !opts.pid_file_path.exists() && !opts.control_sock_path.exists(),
                    Ordering::SeqCst,
                );

                if let Some(parent) = opts.control_sock_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut listener = ah_ipc::IpcListener::bind(&opts.control_sock_path)?;
                log.record("replacement control endpoint bound");
                tokio::spawn(async move {
                    while let Ok(stream) = listener.accept().await {
                        hold_until_client_closes(stream);
                    }
                });
                write_pid_file_atomic(
                    &opts.pid_file_path,
                    &DaemonPidFile {
                        pid: std::process::id(),
                        version: "replacement-test".into(),
                        started_at: chrono::Utc::now().to_rfc3339(),
                        control_sock: opts.control_sock_path,
                        rest: None,
                        fleet: None,
                        acp_sock: None,
                        task_manager_sock: None,
                        database: None,
                        build: None,
                        commit: None,
                        log_file: None,
                    },
                )?;
                log.record("replacement PID file published");
                Ok(())
            })
        }),
    )
    .await
    .expect("ensure_daemon_running_for_tests timed out")
    .expect("ensure_daemon_running_for_tests failed");
    drop(stream);

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "live-PID + missing-socket must respawn once"
    );
    assert!(
        cleanup_observed.load(Ordering::SeqCst),
        "stale PID and socket paths must be cleaned before respawn"
    );

    let raw = std::fs::read_to_string(&env.pid_file).expect("PID file must be present");
    let parsed: DaemonPidFile = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        parsed.version, "replacement-test",
        "PID file should be replaced by the respawned daemon"
    );
    let meta = std::fs::metadata(&env.control_sock).expect("socket should exist");
    use std::os::unix::fs::FileTypeExt;
    assert!(
        meta.file_type().is_socket(),
        "control_sock should be a real UDS"
    );

    let _ = tokio::fs::remove_file(&env.pid_file).await;
    let _ = tokio::fs::remove_file(&env.control_sock).await;
}

/// Honesty test: the production entry point refuses to spawn when
/// `AH_DAEMON_INPROC=1` is set. This guards against tests accidentally
/// fork-spawning the real `ah daemon serve`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn production_entry_refuses_when_inproc_env_set() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("production-entry-refuses-when-inproc-env-set");
    let prev = std::env::var(INPROC_ENV_VAR).ok();
    std::env::set_var(INPROC_ENV_VAR, "1");

    let res = ensure_daemon_running(env.opts()).await;

    match prev {
        Some(v) => std::env::set_var(INPROC_ENV_VAR, v),
        None => std::env::remove_var(INPROC_ENV_VAR),
    }

    let err = match res {
        Ok(_) => panic!("production entry must refuse with INPROC env set"),
        Err(err) => err,
    };
    let msg = format!("{err:#}");
    env.log.record(format!("production refusal: {msg}"));
    assert!(
        msg.contains(INPROC_ENV_VAR),
        "expected INPROC env mention in error, got: {msg}"
    );
}
