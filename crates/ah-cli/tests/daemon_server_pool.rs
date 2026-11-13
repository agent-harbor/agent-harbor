// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Federated-Remote-Daemon M1, end to end through the real daemon: `ah daemon
//! serve` reads the `[servers.<name>]` catalog, keeps one persistent connection
//! to the enabled server through its upstream connection pool, reports it over
//! the control socket (`GetServerConnections`, what `ah servers status`
//! prints), feeds the server's tray frames into the loopback tray endpoint, and
//! drops the connection when the catalog disables the server.
//!
//! The upstream is a loopback stand-in serving the two routes the pool uses.
//! The test writes its own log file and prints its path only on failure.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::convert::Infallible;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_server::server_pool::{ConnectionState, ServerConnectionStatus};
use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use tokio::time::Instant;

const API_KEY: &str = "daemon-pool-fixture-key-3e9f";
/// Cold daemon start runs the database migrations; see `daemon_metrics.rs`.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(120);

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn note(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match self.previous.as_ref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// A loopback upstream: the health probe and the authenticated tray stream
/// (one frame every 200 ms reporting two active agents).
async fn start_upstream(streams: Arc<AtomicUsize>) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route(
            "/api/v1/metrics/tokens",
            get(move |headers: HeaderMap| {
                let streams = streams.clone();
                async move {
                    let authorized = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        == Some(format!("ApiKey {API_KEY}").as_str());
                    if !authorized {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    streams.fetch_add(1, Ordering::SeqCst);
                    let frames = futures::stream::unfold((), |()| async {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        let frame = serde_json::json!({
                            "activeAgents": 2,
                            "tokensPerSec": 4.0,
                            "targetTokensPerSec": 100.0,
                            "scope": "fleet",
                        });
                        Some((
                            Ok::<_, Infallible>(Event::default().data(frame.to_string())),
                            (),
                        ))
                    });
                    Sse::new(frames).keep_alive(KeepAlive::default()).into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, task)
}

fn write_catalog(path: &Path, url: &str, enabled: bool) {
    std::fs::write(
        path,
        format!(
            "[servers.hub]\nurl = \"{url}\"\nauth_mode = \"api_key\"\napi_key = \"{API_KEY}\"\nenabled = {enabled}\n"
        ),
    )
    .unwrap();
}

async fn wait_for_pid_file(path: &Path) -> DaemonPidFile {
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() {
                    return parsed;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the daemon did not publish its PID file within {DAEMON_READY_TIMEOUT:?}");
}

/// Poll the daemon's control socket until `accept` holds for its rows.
async fn wait_for_rows(
    control_sock: &Path,
    timeout: Duration,
    log: &mut TestLog,
    what: &str,
    accept: impl Fn(&[ServerConnectionStatus]) -> bool,
) -> Vec<ServerConnectionStatus> {
    let deadline = Instant::now() + timeout;
    let mut last = Vec::new();
    while Instant::now() < deadline {
        if let Ok(stream) = ah_ipc::connect(control_sock).await {
            let mut stream: ah_ipc::BoxedIpcStream = Box::new(stream);
            match ah_server::rpc::client::server_connections_on_stream(&mut stream).await {
                Ok(rows) => {
                    if accept(&rows) {
                        log.note(format!("{what}: {rows:?}"));
                        return rows;
                    }
                    last = rows;
                }
                Err(err) => log.note(format!("GetServerConnections failed: {err}")),
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    log.note(format!("last rows: {last:?}"));
    panic!("timed out waiting for {what}; last rows: {last:?}");
}

/// The first `data:` payload of the daemon's fleet tray stream for which
/// `accept` holds.
async fn tray_frame_where(
    rest_base: &str,
    timeout: Duration,
    accept: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    use futures::StreamExt;
    let url = format!("{rest_base}/api/v1/metrics/tokens?scope=fleet");
    let response = reqwest::get(&url).await.expect("connect to the tray stream");
    assert!(response.status().is_success(), "{}", response.status());
    let mut body = response.bytes_stream();
    let mut buffer = String::new();
    let deadline = Instant::now() + timeout;
    loop {
        let chunk = tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            body.next(),
        )
        .await
        .expect("tray frame within the timeout")
        .expect("the tray stream stays open")
        .expect("tray stream chunk");
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(end) = buffer.find("\n\n") {
            let event: String = buffer.drain(..end + 2).collect();
            for line in event.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    if let Ok(frame) = serde_json::from_str::<serde_json::Value>(data.trim()) {
                        if accept(&frame) {
                            return frame;
                        }
                    }
                }
            }
        }
    }
}

/// Run the real `ah [--json] servers status` against the daemon (if any) whose
/// PID file is `pid_file`; returns the exit status and stdout.
async fn servers_status(
    log: &mut TestLog,
    ah_home: &Path,
    pid_file: &Path,
    json: bool,
) -> (std::process::ExitStatus, String) {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    if json {
        command.arg("--json");
    }
    command
        .args(["servers", "status"])
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", pid_file)
        .env("AH_SERVERS_CONFIG", ah_home.join("config.toml"))
        .env_remove("AH_DAEMON_CONTROL_SOCK")
        .env_remove("AH_API_KEY")
        .stdin(std::process::Stdio::null());
    let output = tokio::task::spawn_blocking(move || command.reliable_output())
        .await
        .expect("join the ah process")
        .expect("run ah servers status");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.note(format!(
        "ah servers status (json={json}): {} stdout={stdout} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    (output.status, stdout)
}

fn hub_in_frame(frame: &serde_json::Value) -> Option<&serde_json::Value> {
    frame["executors"].as_array()?.iter().find(|executor| {
        executor["deviceName"].as_str().is_some_and(|name| name.starts_with("hub"))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn daemon_pools_catalog_servers_and_reports_them_over_the_control_socket() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("daemon-server-pool");
    let tmp = tempfile::tempdir().unwrap();
    let ah_home = tmp.path().join("ah-home");
    std::fs::create_dir_all(&ah_home).unwrap();
    let catalog = tmp.path().join("config.toml");
    let _home = EnvVarGuard::set("AH_HOME", &ah_home);
    let _servers = EnvVarGuard::set("AH_SERVERS_CONFIG", &catalog);
    let _db = EnvVarGuard::set("AH_DAEMON_DB_PATH", &tmp.path().join("daemon.db"));

    let streams = Arc::new(AtomicUsize::new(0));
    let (upstream_url, upstream) = start_upstream(streams.clone()).await;
    write_catalog(&catalog, &upstream_url, true);
    log.note(format!("upstream {upstream_url}"));

    let pid_file = tmp.path().join("daemon.pid");
    let control_sock = tmp.path().join("daemon.sock");
    let args = ServeArgs {
        idle_timeout: Some(120),
        daemon_child: false,
        pid_file: Some(pid_file.clone()),
        control_sock: Some(control_sock.clone()),
        rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
        rest_port: Some(0),
        no_rest: false,
        webui_pid_file: None,
        acp_sock: None,
        no_acp: true,
        task_manager_sock: Some(tmp.path().join("tm.sock")),
        no_recording: false,
        recordings_dir: Some(tmp.path().join("recordings")),
        remote_server: None,
        target_tokens_per_sec: None,
        upgrade_from: None,
    };
    let daemon = tokio::spawn(args.run());
    let pid = wait_for_pid_file(&pid_file).await;
    let rest = pid.rest.expect("REST endpoint");
    let rest_base = format!("http://{}:{}", rest.host, rest.port);

    let rows = wait_for_rows(
        &control_sock,
        Duration::from_secs(30),
        &mut log,
        "hub online",
        |rows| rows.iter().any(|row| row.name == "hub" && row.state == ConnectionState::Online),
    )
    .await;
    let hub = rows.iter().find(|row| row.name == "hub").unwrap();
    assert_eq!(hub.url, upstream_url);
    assert_eq!(hub.protocol.as_deref(), Some("HTTP/2"), "{hub:?}");
    assert!(hub.stream);
    assert_eq!(
        streams.load(Ordering::SeqCst),
        1,
        "one stream, through the pool only"
    );
    let rendered = serde_json::to_string(&rows).unwrap();
    assert!(
        !rendered.contains(API_KEY),
        "status rows never carry the credential"
    );

    // `ah servers status --json` prints the same rows from the running daemon,
    // in the document shape it also uses without one.
    let (status, stdout) = servers_status(&mut log, &ah_home, &pid_file, true).await;
    assert!(status.success(), "{status}");
    let document: serde_json::Value =
        serde_json::from_str(&stdout).expect("ah servers status --json prints JSON");
    assert_eq!(document["daemon"], "running", "{document}");
    let hub_row = document["servers"]
        .as_array()
        .and_then(|servers| servers.iter().find(|row| row["name"] == "hub"))
        .unwrap_or_else(|| panic!("the hub is listed: {document}"));
    assert_eq!(hub_row["state"], "online", "{document}");
    assert!(
        !stdout.contains(API_KEY),
        "the CLI never prints the credential"
    );

    // The pool's stream feeds the desktop tray's multi-server roll-up.
    let frame = tray_frame_where(&rest_base, Duration::from_secs(15), |frame| {
        hub_in_frame(frame).is_some_and(|hub| hub["online"] == true && hub["activeAgents"] == 2)
    })
    .await;
    log.note(format!("tray frame with the hub: {frame}"));
    assert_eq!(
        streams.load(Ordering::SeqCst),
        1,
        "the tray opened no second stream"
    );

    // Disabling the server in the catalog disconnects it without a restart.
    write_catalog(&catalog, &upstream_url, false);
    wait_for_rows(
        &control_sock,
        Duration::from_secs(30),
        &mut log,
        "hub dropped",
        |rows| rows.iter().all(|row| row.name != "hub"),
    )
    .await;
    let frame = tray_frame_where(&rest_base, Duration::from_secs(15), |frame| {
        hub_in_frame(frame).is_none()
    })
    .await;
    log.note(format!("tray frame without the hub: {frame}"));

    daemon.abort();
    let _ = daemon.await;
    upstream.abort();
}

/// With no daemon running, `ah servers status` says so and exits 0 — and with
/// `--json` it says so in JSON, in the shape it prints for a running daemon
/// (`{"daemon": "not_running", "servers": []}`), never as plain text. It does
/// not start a daemon to answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn servers_status_without_a_daemon_prints_json_and_exits_zero() {
    let mut log = TestLog::new("servers-status-no-daemon");
    let tmp = tempfile::tempdir().unwrap();
    let ah_home = tmp.path().join("ah-home");
    std::fs::create_dir_all(&ah_home).unwrap();
    // No daemon has written this PID file.
    let pid_file = tmp.path().join("daemon.pid");

    let (status, stdout) = servers_status(&mut log, &ah_home, &pid_file, true).await;
    assert!(status.success(), "exit status {status}");
    let document: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|err| panic!("not JSON ({err}): {stdout:?}"));
    assert_eq!(
        document,
        serde_json::json!({ "daemon": "not_running", "servers": [] })
    );

    let (status, stdout) = servers_status(&mut log, &ah_home, &pid_file, false).await;
    assert!(status.success(), "exit status {status}");
    assert_eq!(
        stdout.trim(),
        "no daemon running: no upstream server connections"
    );
    assert!(!pid_file.exists(), "a status query never starts a daemon");
}
