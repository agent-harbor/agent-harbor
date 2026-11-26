// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin-Framework **X8a** verification: a DEPLOYED `ah-rest-server` auto-serves
//! LIVE plugin frames from a supervised host subprocess (no test push), and that
//! subprocess is supervised (crash → restart with backoff; clean shutdown → no
//! orphan). The default (flag-off) server spawns no host and the routes 404.
//!
//! These exercise the REAL production glue: [`PluginHostSupervisor`] spawns the
//! REAL `tsx js-libs/plugin-host/src/serve.ts` host, which loads the X5
//! `repo-stats` worked example over REAL `worker_threads` (github/ci-x/... forge
//! providers composed through the host broker) and streams `panel/web/frame` +
//! `inbox/*` Plugin Protocol messages up its stdout. The supervisor pushes those
//! into the shared `PluginFrameHub`, and a real SSE client reads them off the
//! production `/api/v1/plugin/{frames,inbox}` routes over a live `axum::serve`.

mod plugin_host_support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_server::plugin_frames::routes;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use axum::Router;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The repository root, derived from this crate's manifest dir.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

/// A supervisor config pointed at the real X5 fixture plugins + the real host.
fn host_config() -> PluginHostConfig {
    host_config_with(plugin_host_support::repo_tsx_bin())
}

/// [`host_config`] with the host run by `tsx_bin`.
fn host_config_with(tsx_bin: PathBuf) -> PluginHostConfig {
    let root = repo_root();
    PluginHostConfig {
        plugins_dir: root.join("js-libs/plugin-host/tests/fixtures/plugins-live-x5"),
        tsx_bin,
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    }
}

/// Point the server-side supervisor at the real fixtures/host via env, matching
/// the config knobs `PluginHostConfig::from_env` reads.
fn set_host_env() {
    set_host_env_with(plugin_host_support::repo_tsx_bin());
}

/// [`set_host_env`] with the host run by `tsx_bin`.
fn set_host_env_with(tsx_bin: PathBuf) {
    let root = repo_root();
    std::env::set_var(
        "AH_PLUGIN_HOST_PLUGINS_DIR",
        root.join("js-libs/plugin-host/tests/fixtures/plugins-live-x5"),
    );
    std::env::set_var("AH_PLUGIN_HOST_TSX_BIN", tsx_bin);
    std::env::set_var(
        "AH_PLUGIN_HOST_SERVE_ENTRY",
        root.join("js-libs/plugin-host/src/serve.ts"),
    );
}

async fn spawn_routes() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", routes());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Open an SSE connection to `path` and return the stream once the `200` headers
/// arrive (so the route handler has already subscribed to the hub).
async fn open_sse(addr: std::net::SocketAddr, path: &str) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n\r\n",);
    stream.write_all(req.as_bytes()).await.unwrap();
    let headers = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        headers.contains("HTTP/1.1 200"),
        "expected 200 for {path}, got: {}",
        headers.chars().take(200).collect::<String>()
    );
    stream
}

/// Read from the socket until `needle` appears or the deadline elapses.
async fn read_until(stream: &mut TcpStream, needle: &str, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut acc = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                acc.extend_from_slice(&buf[..n]);
                if String::from_utf8_lossy(&acc).contains(needle) {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&acc).into_owned()
}

/// Read into `acc` until it contains at least `min` occurrences of `needle` or
/// the deadline elapses; returns the final occurrence count.
///
/// Only used by the `#[cfg(unix)]` supervisor-restart test below.
#[cfg(unix)]
async fn read_until_count(
    stream: &mut TcpStream,
    acc: &mut String,
    needle: &str,
    min: usize,
    timeout: Duration,
) -> usize {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    loop {
        if acc.matches(needle).count() >= min {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
            Ok(Err(_)) | Err(_) => break,
        }
    }
    acc.matches(needle).count()
}

/// Whether a PID is currently alive (`kill -0`).
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether a PID is currently alive. Windows has no `kill -0`; query the process
/// table via `sysinfo` (refreshing with `remove_dead_processes = true` so an
/// exited pid resolves to `None`).
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let target = Pid::from_u32(pid);
    let mut system = System::new();
    // Test, Windows only: sysinfo reads just this pid there (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::everything(),
    );
    system.process(target).is_some()
}

/// Wait for the supervisor to report a running child PID.
async fn wait_for_pid(sup: &PluginHostSupervisor, timeout: Duration) -> u32 {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(pid) = sup.child_pid() {
            return pid;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("supervisor never reported a child pid");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// X8a — the deployed server auto-serves LIVE plugin frames + inbox from a real
/// supervised host subprocess (NOT a test push), and 404s with the flag off.
#[tokio::test]
async fn test_deployed_server_auto_serves_plugin_frames() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    set_host_env();

    let addr = spawn_routes().await;

    // Subscribe to BOTH the frames + inbox SSE routes BEFORE the host emits so the
    // broadcast reaches them (the hub does not replay to late subscribers).
    let mut frames = open_sse(addr, "/api/v1/plugin/frames").await;
    let mut inbox = open_sse(addr, "/api/v1/plugin/inbox").await;

    // The server spawns + supervises the host subprocess. This is the SAME entry
    // the deployed server's startup calls; the test pushes NOTHING into the hub.
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("host is spawned when experimental.plugins is on");
    let pid = wait_for_pid(&sup, Duration::from_secs(20)).await;
    assert!(pid_alive(pid), "the spawned host process should be alive");

    // LIVE panel frame: real repo-stats-derived content, composed over real worker
    // threads by the spawned host — content the server never got from a test push.
    let body = read_until(&mut frames, "Repository Stats", Duration::from_secs(30)).await;
    assert!(
        body.contains("event: plugin.panel.web.frame"),
        "expected a demux frame event, got: {body}"
    );
    assert!(
        body.contains("repo-stats:repo-overview"),
        "expected the repo-stats contribution id, got: {body}"
    );
    assert!(
        body.contains("providers:"),
        "expected provider-derived content, got: {body}"
    );

    // LIVE inbox snapshot: the repo-stats consumer's real actionable items.
    let inbox_body = read_until(&mut inbox, "pr.review-requested", Duration::from_secs(30)).await;
    assert!(
        inbox_body.contains("event: plugin.inbox.state"),
        "expected an inbox-state event, got: {inbox_body}"
    );
    assert!(
        inbox_body.contains("repo-stats"),
        "expected the repo-stats attribution, got: {inbox_body}"
    );

    sup.shutdown().await;
}

/// X8a — flag OFF: no host is spawned and every plugin route is `404`.
#[tokio::test]
async fn test_flag_off_spawns_no_host_and_routes_404() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "0");
    // No host is started, so the runner need not be installed.
    set_host_env_with(plugin_host_support::repo_tsx_path());

    // The supervisor entry the server calls returns None: NO child is spawned.
    let sup = PluginHostSupervisor::spawn_if_enabled(host_config_with(
        plugin_host_support::repo_tsx_path(),
    ));
    assert!(
        sup.is_none(),
        "no host subprocess must be spawned when the gate is off"
    );

    // And the routes 404 (revealing no plugin surface).
    let addr = spawn_routes().await;
    for path in ["/api/v1/plugin/frames", "/api/v1/plugin/inbox"] {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let resp = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
        assert!(
            resp.contains("HTTP/1.1 404"),
            "expected 404 for {path} when the gate is off, got: {}",
            resp.chars().take(120).collect::<String>()
        );
    }
}

/// X8a — the supervised host is restarted with backoff after a crash (frames
/// resume) and cleanly terminated on shutdown (no orphan process).
#[cfg(unix)]
#[tokio::test]
async fn test_host_subprocess_supervised_and_recovers() {
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    set_host_env();

    let addr = spawn_routes().await;
    // One long-lived frames subscription: the RESTARTED host re-emits onto it, so
    // "frames resume" is observable on the very same connection.
    let mut frames = open_sse(addr, "/api/v1/plugin/frames").await;

    let sup = PluginHostSupervisor::spawn_if_enabled(host_config())
        .expect("host is spawned when experimental.plugins is on");

    // First child up + first LIVE frame.
    let pid1 = wait_for_pid(&sup, Duration::from_secs(20)).await;
    let mut acc = String::new();
    let count1 = read_until_count(
        &mut frames,
        &mut acc,
        "event: plugin.panel.web.frame",
        1,
        Duration::from_secs(30),
    )
    .await;
    assert!(count1 >= 1, "expected an initial live frame");
    assert!(pid_alive(pid1), "first host process should be alive");

    // CRASH it: SIGKILL the child out from under the supervisor.
    assert!(
        std::process::Command::new("kill")
            .arg("-KILL")
            .arg(pid1.to_string())
            .status()
            .unwrap()
            .success(),
        "failed to kill the host process"
    );

    // The supervisor restarts it (backoff) with a NEW pid, and the restart counter
    // advances.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let pid2 = loop {
        if let Some(pid) = sup.child_pid() {
            if pid != pid1 && sup.restart_count() >= 1 {
                break pid;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!(
                "host was not restarted (restart_count={}, pid={:?})",
                sup.restart_count(),
                sup.child_pid()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_ne!(pid1, pid2, "restart must produce a fresh process");
    assert!(sup.restart_count() >= 1, "restart counter must advance");

    // Frames RESUME: a SECOND frame arrives on the same still-open stream from the
    // restarted host.
    let count2 = read_until_count(
        &mut frames,
        &mut acc,
        "event: plugin.panel.web.frame",
        count1 + 1,
        Duration::from_secs(30),
    )
    .await;
    assert!(
        count2 > count1,
        "frames must resume after restart (before={count1}, after={count2})"
    );

    // CLEAN SHUTDOWN terminates the host: no orphan survives.
    let pid_before_shutdown = sup.child_pid().unwrap_or(pid2);
    sup.shutdown().await;
    assert!(
        sup.child_pid().is_none(),
        "no child pid should remain after shutdown"
    );
    // Give the OS a moment to reap, then assert the process is gone.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while pid_alive(pid_before_shutdown) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !pid_alive(pid_before_shutdown),
        "the host process must be terminated on shutdown (no orphan)"
    );
}
