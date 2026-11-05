// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The unified daemon must actually SERVE on every platform this crate builds
//! for — not merely compile there.
//!
//! This exists because the daemon spent a long time being a Windows no-op:
//! `run_unified_server` was `#[cfg(unix)]` and its `#[cfg(not(unix))]` twin was
//! a one-line `bail!("ah server start is not yet supported on this platform")`.
//! Nothing caught it, because every test that drove the daemon end to end was
//! itself `#![cfg(unix)]` (`daemon_discovery.rs`, `daemon_rpc.rs`,
//! `readiness_handshake.rs`, …). A platform gap guarded only by platform-gated
//! tests is invisible by construction, and this one stayed invisible long
//! enough that every recorded `ah agent record` cell on Windows spawned a
//! daemon that died instantly.
//!
//! So this file is deliberately NOT `cfg`-gated. It asserts the observable
//! contract rather than any internal detail:
//!
//!   1. the daemon starts and publishes its discovery beacon (the PID file),
//!   2. a client can find and connect to the advertised control socket — a
//!      Unix domain socket on POSIX, a named pipe on Windows, resolved by the
//!      same `ah_ipc` path→endpoint mapping on both sides, and
//!   3. the connection carries a real request/response RPC round trip.
//!
//! Step 3 matters as much as steps 1–2: a daemon process that merely stays
//! alive proves nothing, and binding without discovery working proves nothing
//! either. Only an answered RPC proves the whole path.
//!
//! Any regression that puts the daemon back behind a platform bail — or that
//! breaks Windows pipe-name agreement between the binding daemon and the
//! connecting client — fails here on the platform it breaks.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_core::task_manager::TaskManager;
use ah_server::rpc::client::RpcTaskManager;
use tokio::time::Instant;

/// Budget for the daemon to publish its PID file. A cold start runs the full
/// sqlx migration set against a fresh database, which is fsync-bound and slow
/// on a loaded host, so this is generous. It is still finite: the failure it
/// guards (a daemon that bails immediately) is detected by the exited-task
/// check below and reported long before this elapses.
const STARTUP_BUDGET: Duration = Duration::from_secs(90);

/// Budget for the connect + RPC round trip once the daemon is serving.
const RPC_BUDGET: Duration = Duration::from_secs(30);

/// Restores an environment variable to its previous value on drop, so a test
/// that isolates the daemon's state directory cannot leak that isolation (or a
/// tempdir path that no longer exists) into any later test in this binary.
struct EnvGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn unset(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// Append a line to this test's own log file and return its path, so a failure
/// message can point at a file instead of dumping detail into the console.
fn test_log(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/daemon-serves-on-every-platform");
    std::fs::create_dir_all(&dir).expect("create test log dir");
    let path = dir.join(format!("{name}-{}.log", std::process::id()));
    std::fs::write(
        &path,
        format!(
            "test={name}\nos={}\npid={}\n",
            std::env::consts::OS,
            std::process::id()
        ),
    )
    .expect("write test log");
    path
}

fn append_log(path: &Path, line: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// A daemon configured with every optional surface switched off. Only the
/// control socket is exercised, which is precisely the surface whose platform
/// portability is under test — REST is plain TCP and was never the gap, and the
/// ACP / recording listeners would only add startup cost here.
fn control_socket_only_serve_args(pid_file: &Path, control_sock: &Path) -> ServeArgs {
    ServeArgs {
        idle_timeout: Some(300),
        daemon_child: false,
        pid_file: Some(pid_file.to_path_buf()),
        control_sock: Some(control_sock.to_path_buf()),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn unified_daemon_serves_and_answers_control_socket_rpc_on_this_platform() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = test_log("unified_daemon_serves_and_answers_control_socket_rpc");

    // Isolate every piece of process-global daemon state under one tempdir:
    // `AH_HOME` redirects the task manager's SQLite database and the daemon's
    // own database away from the developer's real state, so this test neither
    // reads nor corrupts it. The reconciler is off because it dials cloud
    // orchestrators and contributes nothing to the contract under test.
    let home = tempfile::tempdir().expect("create isolated AH_HOME");
    let _ah_home = EnvGuard::set("AH_HOME", home.path());
    let _reconcile = EnvGuard::set("AH_FS_RECONCILE_ENABLED", "0");
    // A readiness token inherited from whatever spawned the test runner names a
    // channel this daemon does not own; drop it so the daemon does not signal a
    // stranger.
    let _ready_token = EnvGuard::unset(ah_server::client::READY_TOKEN_ENV);

    let pid_file = home.path().join("server.pid");
    // A plain filesystem path on purpose: on Windows this is NOT created as a
    // file, it is mapped to a named pipe by `ah_ipc`. The daemon binds through
    // that mapping and the client resolves the same path through it, so this
    // asserts the two agree — the thing that actually makes discovery work.
    let control_sock = home.path().join("daemon.sock");

    let daemon = tokio::spawn(control_socket_only_serve_args(&pid_file, &control_sock).run());

    // Wait for the discovery beacon. If the daemon task finishes first it has
    // failed — surface its error verbatim, because "not yet supported on this
    // platform" is exactly the regression this test exists to name.
    let deadline = Instant::now() + STARTUP_BUDGET;
    loop {
        if daemon.is_finished() {
            let outcome = daemon.await.expect("daemon task panicked");
            let rendered = match outcome {
                Ok(()) => "daemon exited successfully without publishing a PID file".to_string(),
                Err(err) => format!("{err:#}"),
            };
            append_log(&log, &format!("daemon_exited_early: {rendered}"));
            panic!(
                "the unified daemon must serve on {}, but it exited during startup: {rendered}; \
                 log={}",
                std::env::consts::OS,
                log.display()
            );
        }
        if pid_file.exists() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not publish {} within {STARTUP_BUDGET:?} on {}; log={}",
            pid_file.display(),
            std::env::consts::OS,
            log.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let raw = std::fs::read_to_string(&pid_file).expect("read daemon PID file");
    let published: DaemonPidFile = serde_json::from_str(&raw).expect("parse daemon PID file");
    append_log(&log, &format!("pid_file={raw}"));
    assert_eq!(
        published.pid,
        std::process::id(),
        "the in-process daemon must own the PID file it published; log={}",
        log.display()
    );
    assert_eq!(
        published.control_sock,
        control_sock,
        "the PID file must advertise the control socket clients were told to use, \
         otherwise discovery cannot find it; log={}",
        log.display()
    );

    // Discovery + connect, using the SAME `ah_ipc` mapping the daemon bound
    // with. On Windows this is where a pipe-name disagreement between the two
    // sides would surface.
    let stream = tokio::time::timeout(RPC_BUDGET, ah_ipc::connect(&published.control_sock))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "connecting to the advertised control socket {} timed out after {RPC_BUDGET:?} \
                 on {}; log={}",
                published.control_sock.display(),
                std::env::consts::OS,
                log.display()
            )
        })
        .unwrap_or_else(|err| {
            panic!(
                "could not connect to the advertised control socket {} on {}: {err}; log={}",
                published.control_sock.display(),
                std::env::consts::OS,
                log.display()
            )
        });

    // The load-bearing assertion: a real request/response RPC over that
    // connection. A daemon that binds but never serves, or that accepts and
    // drops, fails here.
    let rpc = RpcTaskManager::connect(stream)
        .await
        .expect("wrap control stream in RPC client");
    let (tasks, executions) = tokio::time::timeout(RPC_BUDGET, rpc.get_initial_tasks())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the daemon accepted the control connection but never answered \
                 GetInitialTasks within {RPC_BUDGET:?} on {}; log={}",
                std::env::consts::OS,
                log.display()
            )
        });
    append_log(
        &log,
        &format!(
            "rpc_round_trip_ok tasks={} executions={}",
            tasks.len(),
            executions.len()
        ),
    );

    drop(rpc);
    daemon.abort();
    let _ = daemon.await;
}
