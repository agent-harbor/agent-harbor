// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for M6: the unified daemon binds the ACP UDS and
//! the standalone ACP daemon spawning path is removed. `ah acp server`
//! becomes a thin client that ensures the unified daemon is up and
//! bridges stdio to `acp_sock`.
//!
//! Acceptance coverage map:
//! - F1 — `acp_thin_client_uses_unified_daemon`
//!   (cold-start: no daemon → ensure_daemon_running spawns unified
//!   daemon in-process → discovery returns acp_sock → end-to-end bridge
//!   round-trip through the daemon's ACP listener)
//! - F2 — `legacy_spawn_helpers_are_removed`
//!   (structural: source no longer references the M5 spawn helpers)
//! - PID file — `pid_file_carries_acp_sock` and the F1 test both assert
//!   `daemon.pid.acp_sock` is set and matches the bound path.

#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_server::client::{EnsureDaemonOptions, ensure_daemon_running_for_tests};
use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use tokio::io::AsyncWriteExt;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-cli/daemon-acp");
        std::fs::create_dir_all(&log_dir).expect("create daemon ACP test log directory");
        let path = log_dir.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create daemon ACP test log");
        Self { path, file }
    }

    fn write_line(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write daemon ACP test log");
        self.file.flush().expect("flush daemon ACP test log");
    }

    fn failure_hint(&self) -> String {
        format!("full log: {}", self.path.display())
    }
}

/// Process-environment override scoped to one serial integration test.
struct EnvOverride {
    name: &'static str,
    previous: Option<OsString>,
}

impl EnvOverride {
    fn set(name: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(name);
        std::env::set_var(name, value);
        Self { name, previous }
    }
}

impl Drop for EnvOverride {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var(self.name, value),
            None => std::env::remove_var(self.name),
        }
    }
}

struct TestEnv {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    acp_sock: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let acp_sock = tmp.path().join("acp.sock");
        Self {
            _tmp: tmp,
            pid_file,
            control_sock,
            acp_sock,
        }
    }

    fn serve_args_with_acp(&self, idle_timeout: u64, remote_server: Option<String>) -> ServeArgs {
        ServeArgs {
            idle_timeout: Some(idle_timeout),
            daemon_child: false,
            pid_file: Some(self.pid_file.clone()),
            control_sock: Some(self.control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: None,
            no_rest: true,
            webui_pid_file: None,
            acp_sock: Some(self.acp_sock.clone()),
            no_acp: false,
            task_manager_sock: None,
            no_recording: true,
            recordings_dir: None,
            remote_server,
            target_tokens_per_sec: None,
            upgrade_from: None,
        }
    }
}

async fn wait_for_pid_file_with_acp(
    path: &std::path::Path,
    timeout: Duration,
) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.acp_sock.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

async fn wait_for_path(path: &std::path::Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Wait for the PID file to appear and parse cleanly. The unified daemon
/// writes the PID file ONLY after every UDS listener has been bound, so
/// this poll is the canonical "daemon is fully up" signal — including
/// for the `--no-acp` variant which advertises only `control_sock`.
async fn wait_for_pid_file(path: &std::path::Path, timeout: Duration) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                return Some(parsed);
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

/// F1 + PID file: cold-start `ah acp server` flow through the unified
/// daemon. The test:
///   1. Starts a WebSocket echo server (the upstream the daemon's ACP
///      handler will forward to).
///   2. Drives `ensure_daemon_running_for_tests` with a closure that
///      runs the unified daemon in-process with --remote-server pointed
///      at the WS server.
///   3. Asserts the daemon advertised `acp_sock` in its PID file and
///      that the path matches the bound socket.
///   4. Connects to `acp_sock`, writes a line, and reads the echo back
///      through the daemon's ACP bridge — proving the WS upstream is
///      reachable end-to-end.
///   5. Asserts the spawn closure ran exactly once (no extra children).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn acp_thin_client_uses_unified_daemon() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("acp-thin-client-uses-unified-daemon");
    // This acceptance test covers daemon discovery and the ACP bridge. The
    // filesystem reconciler deliberately completes host-wide recovery before
    // the daemon publishes readiness, and can wait on real ZFS/AgentHarborFS state
    // that is unrelated to the isolated ACP fixture. Disable that independently
    // tested startup subsystem so this test's five-second budget measures only
    // the cold-start and bridge contract described above.
    let _fs_reconcile_override = EnvOverride::set("AH_FS_RECONCILE_ENABLED", "0");
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));
    log.write_line(format!("pid_file={}", env.pid_file.display()));
    log.write_line(format!("control_sock={}", env.control_sock.display()));
    log.write_line(format!("acp_sock={}", env.acp_sock.display()));
    log.write_line("AH_FS_RECONCILE_ENABLED=0 (unrelated startup subsystem isolated)");

    // Upstream WebSocket echo server. The daemon's ACP bridge forwards
    // frames here; reading them back proves the bridge worked.
    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let ws_addr = ws_listener.local_addr().unwrap();
    log.write_line(format!("upstream_ws={ws_addr}"));
    let ws_server = tokio::spawn(async move {
        loop {
            let (stream, _) = match ws_listener.accept().await {
                Ok(v) => v,
                Err(_) => break,
            };
            tokio::spawn(async move {
                if let Ok(ws) = tokio_tungstenite::accept_async(stream).await {
                    let (mut sink, mut stream) = ws.split();
                    while let Some(msg) = stream.next().await {
                        if let Ok(msg) = msg {
                            if let Ok(text) = msg.to_text() {
                                let _ = sink.send(Message::Text(text.to_string())).await;
                            }
                        }
                    }
                }
            });
        }
    });

    let opts = EnsureDaemonOptions {
        pid_file_path: env.pid_file.clone(),
        control_sock_path: env.control_sock.clone(),
        spawn_args: vec!["unused-by-tests".into()],
        spawn_env: Vec::new(),
        expected_version: None,
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        overall_timeout: Duration::from_secs(5),
        launchd_registration: None,
    };

    let counter_for_closure = counter.clone();
    let pid_file = env.pid_file.clone();
    let control_sock = env.control_sock.clone();
    let acp_sock = env.acp_sock.clone();
    let remote = format!("ws://{}/", ws_addr);
    let inproc = move |_o: EnsureDaemonOptions| -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<()>> + Send>,
    > {
        let counter = counter_for_closure.clone();
        let pid_file = pid_file.clone();
        let control_sock = control_sock.clone();
        let acp_sock = acp_sock.clone();
        let remote = remote.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            ServeArgs {
                idle_timeout: Some(30),
                daemon_child: false,
                pid_file: Some(pid_file),
                control_sock: Some(control_sock),
                rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
                rest_port: None,
                no_rest: true,
                webui_pid_file: None,
                acp_sock: Some(acp_sock),
                no_acp: false,
                task_manager_sock: None,
                no_recording: true,
                recordings_dir: None,
                remote_server: Some(remote),
                target_tokens_per_sec: None,
                upgrade_from: None,
            }
            .run()
            .await
        })
    };

    let stream_result = tokio::time::timeout(
        Duration::from_secs(6),
        ensure_daemon_running_for_tests(opts, inproc),
    )
    .await;
    log.write_line(format!(
        "ensure_result={}",
        match &stream_result {
            Ok(Ok(_)) => "connected".to_string(),
            Ok(Err(err)) => format!("error: {err:#}"),
            Err(err) => format!("outer timeout: {err}"),
        }
    ));
    let stream = stream_result
        .unwrap_or_else(|err| {
            panic!(
                "ensure_daemon_running_for_tests timed out: {err}; {}",
                log.failure_hint()
            )
        })
        .unwrap_or_else(|err| {
            panic!(
                "ensure_daemon_running_for_tests failed: {err:#}; {}",
                log.failure_hint()
            )
        });
    drop(stream);

    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "unified daemon must be started exactly once; {}",
        log.failure_hint()
    );

    let pid = wait_for_pid_file_with_acp(&env.pid_file, Duration::from_secs(3))
        .await
        .unwrap_or_else(|| panic!("daemon should advertise acp_sock; {}", log.failure_hint()));
    let advertised_acp = pid.acp_sock.expect("acp_sock present");
    log.write_line(format!("advertised_acp={}", advertised_acp.display()));
    assert_eq!(
        advertised_acp,
        env.acp_sock,
        "PID file's acp_sock should match the bound socket path; {}",
        log.failure_hint()
    );

    assert!(
        wait_for_path(&env.acp_sock, Duration::from_secs(2)).await,
        "ACP socket should appear on disk; {}",
        log.failure_hint()
    );

    // End-to-end bridge round-trip: connect to acp_sock and exchange a
    // line through the daemon → upstream WS echo → back.
    let mut conn = tokio::net::UnixStream::connect(&env.acp_sock).await.expect("connect acp");
    conn.write_all(b"hello\n").await.expect("write");
    let (reader, _writer) = conn.split();
    let mut buf_reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();
    use tokio::io::AsyncBufReadExt;
    let read_res =
        tokio::time::timeout(Duration::from_secs(3), buf_reader.read_line(&mut line)).await;
    let _ = read_res
        .unwrap_or_else(|err| {
            panic!(
                "acp bridge round-trip should complete within 3s: {err}; {}",
                log.failure_hint()
            )
        })
        .unwrap_or_else(|err| panic!("read failed: {err}; {}", log.failure_hint()));
    log.write_line(format!("bridge_response={:?}", line.trim()));
    assert_eq!(
        line.trim(),
        "hello",
        "expected echo through daemon; {}",
        log.failure_hint()
    );

    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.acp_sock);
    ws_server.abort();
    log.write_line("result=pass");
}

/// F1 (cold-start, structural): the unified daemon's `ServeArgs::run`
/// (with `acp_sock: Some(...)`, `no_acp: false`) binds the ACP UDS and
/// records it in the PID file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn pid_file_carries_acp_sock() {
    let env = TestEnv::new();
    let args = env.serve_args_with_acp(60, None);

    let handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_acp(&env.pid_file, Duration::from_secs(5))
        .await
        .expect("PID file with acp_sock should appear");
    assert_eq!(
        pid.acp_sock.unwrap(),
        env.acp_sock,
        "daemon.pid.acp_sock must match the bound path"
    );
    assert!(
        env.acp_sock.exists(),
        "acp_sock should be bound: {}",
        env.acp_sock.display()
    );

    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.acp_sock);
}

/// F2: the M5 standalone ACP daemon spawn helpers are removed from
/// `acp.rs`. This is a structural assertion — production callers go
/// through `ensure_daemon_running` now, and the source must reflect
/// that.
#[test]
#[serial_test::parallel(env)]
fn legacy_spawn_helpers_are_removed() {
    let acp_src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/acp.rs"))
        .expect("read acp.rs");
    assert!(
        !acp_src.contains("fn spawn_access_point_daemon"),
        "spawn_access_point_daemon must be removed from acp.rs"
    );
    assert!(
        !acp_src.contains("fn spawn_local_access_point_daemon"),
        "spawn_local_access_point_daemon must be removed from acp.rs"
    );
    assert!(
        !acp_src.contains("fn run_access_point_daemon"),
        "run_access_point_daemon must be removed from acp.rs (the unified daemon hosts the ACP listener now)"
    );
}

/// `--no-acp` honors the disable-ACP override: the daemon binds only
/// the control socket and `daemon.pid.acp_sock` stays unset.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn no_acp_flag_skips_acp_listener() {
    let env = TestEnv::new();
    let mut args = env.serve_args_with_acp(60, None);
    args.no_acp = true;

    let handle = tokio::spawn(args.run());

    // The unified daemon now writes its PID file only after every UDS
    // listener has been bound. So the PID file's appearance is the
    // canonical "daemon is fully up" signal; once we see it, the
    // control socket is guaranteed to exist on disk too.
    let parsed = wait_for_pid_file(&env.pid_file, Duration::from_secs(5))
        .await
        .expect("PID file should appear");
    assert!(
        parsed.acp_sock.is_none(),
        "daemon.pid.acp_sock must be unset when --no-acp is given"
    );
    assert!(
        env.control_sock.exists(),
        "control socket should be bound by the time the PID file is visible"
    );
    assert!(
        !env.acp_sock.exists(),
        "ACP socket must not be bound when --no-acp is given"
    );

    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
}
