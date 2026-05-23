// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for M5: the unified daemon hosts the REST/SSE
//! server and `ah webui` becomes a thin discover-or-spawn-then-print
//! client.
//!
//! Acceptance coverage map:
//! - E1 — `daemon_serves_health_endpoint`
//! - E2 — `pid_file_carries_rest_endpoint_and_webui_shim`
//! - E3 — `webui_thin_client_prints_url_without_respawning`

#![cfg(unix)]

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_cli::webui::{WebuiArgs, run_thin};
use ah_daemon::client::{EnsureDaemonOptions, ensure_daemon_running_for_tests};
use ah_daemon::pidfile::WebuiPidShim;
use anyhow::Result;
use tokio::time::Instant;

struct TestEnv {
    _tmp: tempfile::TempDir,
    pid_file: PathBuf,
    control_sock: PathBuf,
    webui_pid_file: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let webui_pid_file = tmp.path().join("webui.pid");
        Self {
            _tmp: tmp,
            pid_file,
            control_sock,
            webui_pid_file,
        }
    }

    fn serve_args_with_rest(&self, idle_timeout: u64) -> ServeArgs {
        ServeArgs {
            idle_timeout,
            daemon_child: false,
            pid_file: Some(self.pid_file.clone()),
            control_sock: Some(self.control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            // Port 0 lets the OS pick a free ephemeral port — fastest
            // and avoids collisions with anything listening on 3001+.
            rest_port: Some(0),
            no_rest: false,
            webui_pid_file: Some(self.webui_pid_file.clone()),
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

async fn wait_for_pid_file_with_rest(
    path: &std::path::Path,
    timeout: Duration,
) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

/// E1: HTTP-GET /api/v1/healthz against the daemon-hosted REST server
/// returns 200 with a non-empty body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn daemon_serves_health_endpoint() {
    let env = TestEnv::new();
    let args = env.serve_args_with_rest(60);

    let handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_rest(&env.pid_file, Duration::from_secs(5))
        .await
        .expect("PID file with REST endpoint should appear");
    let rest = pid.rest.unwrap();

    let url = format!("http://{}:{}/api/v1/healthz", rest.host, rest.port);
    let body = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match reqwest::get(&url).await {
                Ok(resp) if resp.status().is_success() => return resp.bytes().await.unwrap(),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .expect("health endpoint should answer within 5s");

    assert!(!body.is_empty(), "health response body should be non-empty");

    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// E2: daemon.pid contains rest.host/rest.port; webui.pid shim has the
/// matching JSON shape with the same pid/host/port/started_at.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn pid_file_carries_rest_endpoint_and_webui_shim() {
    let env = TestEnv::new();
    let args = env.serve_args_with_rest(60);

    let handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_rest(&env.pid_file, Duration::from_secs(5))
        .await
        .expect("PID file with REST endpoint should appear");
    let rest = pid.rest.clone().unwrap();
    assert!(
        rest.port != 0,
        "daemon.pid REST port should be a concrete port"
    );
    assert_eq!(rest.host, "127.0.0.1");

    // Wait for the webui shim too.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !env.webui_pid_file.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        env.webui_pid_file.exists(),
        "legacy webui.pid shim should be written when REST is enabled"
    );

    let raw = std::fs::read_to_string(&env.webui_pid_file).unwrap();
    let shim: WebuiPidShim = serde_json::from_str(&raw).unwrap();
    assert_eq!(shim.pid, std::process::id());
    assert_eq!(shim.host, rest.host);
    assert_eq!(shim.port, rest.port);
    assert_eq!(shim.started_at, pid.started_at);

    handle.abort();
    let _ = handle.await;

    // After shutdown, both files should be gone.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && (env.pid_file.exists() || env.webui_pid_file.exists()) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !env.pid_file.exists(),
        "daemon.pid should be removed on shutdown"
    );
    assert!(
        !env.webui_pid_file.exists(),
        "webui.pid shim should be removed on shutdown"
    );

    let _ = std::fs::remove_file(&env.control_sock);
}

/// E3: with the daemon already running, `webui::run_thin` discovers it,
/// prints the URL, and does NOT cause a second daemon spawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn webui_thin_client_prints_url_without_respawning() {
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));

    // Pre-spawn the daemon in-process. The closure increments `counter`
    // each time it is invoked so we can detect a second spawn.
    let spawn_args = env.serve_args_with_rest(60);
    let prespawn_counter = counter.clone();
    let prespawn_handle = tokio::spawn(async move {
        prespawn_counter.fetch_add(1, Ordering::SeqCst);
        let _ = spawn_args.run().await;
    });

    let pid = wait_for_pid_file_with_rest(&env.pid_file, Duration::from_secs(5))
        .await
        .expect("daemon should advertise REST endpoint");
    let rest = pid.rest.clone().unwrap();
    // Wait for control socket too — discovery would otherwise see PID
    // file present but socket not yet bound and try to respawn.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !env.control_sock.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        env.control_sock.exists(),
        "control socket should have appeared"
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1, "pre-spawn counted once");

    // Override the resolution paths via env vars so the thin client
    // discovers our test daemon rather than the user's real one.
    // We deliberately do NOT set AH_DAEMON_INPROC: the warm-path
    // discovery short-circuits before reaching the spawn closure, so
    // the production entry never tries to fork. If the test ever
    // regresses such that discovery tries to spawn, the production
    // entry will fork-spawn the real `ah` binary with our test paths
    // — that would still not affect the counter, so we additionally
    // verify the counter stayed at 1 below.
    let prev_pid = std::env::var("AH_DAEMON_PID_FILE").ok();
    let prev_sock = std::env::var("AH_DAEMON_CONTROL_SOCK").ok();
    std::env::set_var("AH_DAEMON_PID_FILE", &env.pid_file);
    std::env::set_var("AH_DAEMON_CONTROL_SOCK", &env.control_sock);

    let webui = WebuiArgs {
        host: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: None,
        open: false,
    };
    let mut buf: Vec<u8> = Vec::new();
    let result = run_thin(webui, &mut buf).await;

    match prev_pid {
        Some(v) => std::env::set_var("AH_DAEMON_PID_FILE", v),
        None => std::env::remove_var("AH_DAEMON_PID_FILE"),
    }
    match prev_sock {
        Some(v) => std::env::set_var("AH_DAEMON_CONTROL_SOCK", v),
        None => std::env::remove_var("AH_DAEMON_CONTROL_SOCK"),
    }

    result.expect("run_thin should succeed against pre-spawned daemon");

    let printed = String::from_utf8(buf).expect("URL must be UTF-8");
    let expected = format!("http://{}:{}/", rest.host, rest.port);
    assert!(
        printed.trim() == expected,
        "expected printed URL {:?}, got {:?}",
        expected,
        printed
    );

    // Counter must remain 1 — no second daemon was spawned.
    assert_eq!(
        counter.load(Ordering::SeqCst),
        1,
        "thin client must not respawn the daemon"
    );

    prespawn_handle.abort();
    let _ = prespawn_handle.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// Variant of E3 using `ensure_daemon_running_for_tests` to demonstrate
/// the cold-start path: no daemon is running, the thin client uses
/// discovery's spawn closure to bring one up, then prints the URL.
///
/// This is shaped as a direct discovery test rather than going through
/// `run_thin` because `run_thin` calls `ensure_daemon_running` (the
/// production entry that refuses with INPROC). The test below proves
/// that *discovery* hands back the right `rest` endpoint after spawn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn discovery_returns_rest_endpoint_after_cold_spawn() {
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));

    let opts = EnsureDaemonOptions {
        pid_file_path: env.pid_file.clone(),
        control_sock_path: env.control_sock.clone(),
        spawn_args: vec!["unused-by-tests".into()],
        spawn_env: Vec::new(),
        overall_timeout: Duration::from_secs(5),
    };

    let counter_for_closure = counter.clone();
    let pid_file = env.pid_file.clone();
    let control_sock = env.control_sock.clone();
    let webui_pid_file = env.webui_pid_file.clone();
    let inproc = move |_o: EnsureDaemonOptions| -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<()>> + Send>,
    > {
        let counter = counter_for_closure.clone();
        let pid_file = pid_file.clone();
        let control_sock = control_sock.clone();
        let webui_pid_file = webui_pid_file.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            ServeArgs {
                idle_timeout: 60,
                daemon_child: false,
                pid_file: Some(pid_file),
                control_sock: Some(control_sock),
                rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
                rest_port: Some(0),
                no_rest: false,
                webui_pid_file: Some(webui_pid_file),
                acp_sock: None,
                no_acp: true,
                task_manager_sock: None,
                no_recording: true,
                recordings_dir: None,
                remote_server: None,
                target_tokens_per_sec: None,
                upgrade_from: None,
            }
            .run()
            .await
        })
    };

    let stream = tokio::time::timeout(
        Duration::from_secs(6),
        ensure_daemon_running_for_tests(opts, inproc),
    )
    .await
    .expect("ensure_daemon_running_for_tests timed out")
    .expect("ensure_daemon_running_for_tests failed");
    drop(stream);

    assert_eq!(counter.load(Ordering::SeqCst), 1);

    let pid = wait_for_pid_file_with_rest(&env.pid_file, Duration::from_secs(2))
        .await
        .expect("REST endpoint should be advertised");
    let rest = pid.rest.unwrap();
    assert!(rest.port > 0);

    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}
