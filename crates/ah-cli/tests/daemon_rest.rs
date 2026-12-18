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
//! - SDS5 — `webui_credentials_reach_data_endpoints_and_a_sandboxed_peer_gets_none`
//!   (the WebUI login link, the GUI token, and the control socket's refusal
//!   of a peer in a nested PID namespace)
//! - Department SaaS Connectors decision Q —
//!   `e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox` (a peer
//!   in a real `ah sandbox` is refused every UI credential the daemon mints;
//!   `webui_credential_mint_peer` is that peer)
//! - SDS6 — `cli_passphrase_and_audit_commands_drive_the_daemons_step_up`
//!   (`ah chat-history passphrase set` and `ah audit data-sources` against
//!   the daemon's step-up and audit log)
//! - Account limits AL3 — `daemon_lists_its_credential_registry_on_the_account_limits_endpoint`
//!   (the daemon's registry wiring behind the SDS5 data-endpoint guard)

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, RestEndpoint, ServeArgs};
use ah_cli::webui::{WebuiArgs, run_thin};
use ah_core::task_manager_wire::{RegisterSessionPayload, TaskManagerMessage};
use ah_local_db::{DEFAULT_TENANT_ID, Database, test_insert_minimal_session_row};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_server::client::{EnsureDaemonOptions, ensure_daemon_running_for_tests};
use ah_server::pidfile::WebuiPidShim;
use anyhow::{Context, Result, bail};
use axum::{Json, Router, http::StatusCode, routing::get};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::time::Instant;

/// Load-tolerant readiness budget for daemon cold start.
///
/// The daemon's first start opens the SQLite database and runs dozens of
/// sqlx migration statements (a single `ALTER TABLE` was measured at ~1.7 s
/// even on an otherwise idle host, with whole-startup-to-PID-file ~7.4 s)
/// before it binds the REST server + control / task-manager sockets and
/// writes its PID file. Under full `just test-rust` parallelism (32 cores
/// saturated, load average well above core count) that startup stretches
/// to tens of seconds. These are *readiness* waits — they do not assert any
/// product behavior, so a generous bound is legitimate resilience.
///
/// NOTE: this value must stay below this binary's nextest kill ceiling so a
/// genuine hang yields a clean test-level error rather than a SIGKILL. The
/// `daemon_rest` binary needs an extended nextest timeout group for that to
/// hold (see the report); on the bare default profile (30 s × 2 = 60 s) a
/// 120 s budget cannot be reached.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Build (once per test binary) a fully-migrated daemon SQLite DB and return
/// its path. The expensive part of a daemon cold start is the first-ever run
/// of the ~60 idempotent sqlx migration statements against a *fresh* DB; each
/// `ALTER` is fsync-bound and balloons to seconds under I/O contention. A
/// production daemon pays that cost exactly once because its DB persists; the
/// tests otherwise pay it on every run because they use a fresh DB.
///
/// We pre-build a migrated template here and copy it per-test (see
/// `TestEnv::new`). The daemon still performs its real startup — open the DB,
/// run the now-idempotent migrate check (a fast no-op on an already-migrated
/// DB), bind its sockets, write the PID file — so no behavioral assertion is
/// weakened; only the one-time migration cost is removed, exactly mirroring a
/// real persistent daemon's normal restart.
fn seeded_daemon_db() -> &'static std::path::Path {
    use std::sync::OnceLock;
    static TEMPLATE: OnceLock<tempfile::NamedTempFile> = OnceLock::new();
    TEMPLATE
        .get_or_init(|| {
            // Build the template on a dedicated OS thread: this initializer can
            // be reached from within a `#[tokio::test]` runtime, and creating a
            // new runtime + `block_on` from a runtime thread panics. A separate
            // thread gives the blocking build a clean, runtime-free context.
            std::thread::spawn(|| {
                let f = tempfile::NamedTempFile::new().expect("daemon db template");
                let url = format!("sqlite:{}", f.path().display());
                let rt =
                    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async {
                    let db = ah_local_db::Database::open(&url, &Default::default())
                        .await
                        .expect("migrate template");
                    db.close().await;
                });
                f
            })
            .join()
            .expect("build daemon db template")
        })
        .path()
}

fn socket_safe_tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .expect("create socket-safe daemon REST tempdir")
}

struct TestEnv {
    _tmp: tempfile::TempDir,
    _runtime_tmp: tempfile::TempDir,
    /// Per-test copy of the migrated daemon DB template. `AH_DAEMON_DB_PATH`
    /// points the daemon at it so cold start skips the one-time migration
    /// cost. Kept alive for the test's duration.
    _db: tempfile::NamedTempFile,
    pid_file: PathBuf,
    control_sock: PathBuf,
    webui_pid_file: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let runtime_tmp = socket_safe_tempdir("ah-daemon-rest-runtime-");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = runtime_tmp.path().join("daemon.sock");
        let webui_pid_file = tmp.path().join("webui.pid");
        // Seed this test's daemon DB from the migrated template and route the
        // daemon at it. These tests are `#[serial_test::serial]`, so the
        // process-global env var is safe.
        let db = tempfile::NamedTempFile::new().expect("per-test daemon db");
        std::fs::copy(seeded_daemon_db(), db.path()).expect("copy seeded daemon db");
        std::env::set_var("AH_DAEMON_DB_PATH", db.path());
        Self {
            _tmp: tmp,
            _runtime_tmp: runtime_tmp,
            _db: db,
            pid_file,
            control_sock,
            webui_pid_file,
        }
    }

    fn serve_args_with_rest(&self, idle_timeout: u64) -> ServeArgs {
        ServeArgs {
            idle_timeout: Some(idle_timeout),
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

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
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

async fn wait_for_rest_health(
    rest: &ah_cli::daemon::RestEndpoint,
    timeout: Duration,
) -> Result<()> {
    let url = format!("http://{}:{}/api/v1/healthz", rest.host, rest.port);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(response) = reqwest::get(&url).await {
            if response.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("timed out waiting for REST health endpoint at {url}")
}

async fn rest_session_list(rest: &ah_cli::daemon::RestEndpoint, status: &str) -> Result<Value> {
    let url = format!(
        "http://{}:{}/api/v1/sessions?status={}",
        rest.host, rest.port, status
    );
    let response = reqwest::get(&url).await?;
    let status_code = response.status();
    let body = response.text().await?;
    if !status_code.is_success() {
        bail!("GET {url} failed with {status_code}: {body}");
    }
    serde_json::from_str(&body).with_context(|| format!("parse session list JSON from {url}"))
}

async fn spawn_unhealthy_sessions_rest() -> Result<(RestEndpoint, tokio::task::JoinHandle<()>)> {
    async fn unhealthy_session_schema() -> (StatusCode, Json<Value>) {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "title": "Service Unavailable",
                "detail": "Database session schema is not ready: no such table: sessions"
            })),
        )
    }

    let app = Router::new()
        .route("/api/v1/healthz", get(|| async { "ok" }))
        .route("/api/v1/readyz", get(unhealthy_session_schema));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind unhealthy REST server")?;
    let addr = listener.local_addr().context("unhealthy REST local_addr")?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((
        RestEndpoint {
            host: addr.ip().to_string(),
            port: addr.port(),
        },
        handle,
    ))
}

/// A live but stale daemon's control socket: it accepts, and holds each
/// connection until the client closes it, as a real daemon does.
///
/// Dropping the stream on accept made the client's check of the listener's
/// kernel credentials (`ah_ipc::connect_trusted`) race the drop on macOS:
/// Darwin answers `LOCAL_PEERPID` with `ENOTCONN` once the server end is
/// closed, so the client refused the socket ("the connection carries no
/// kernel peer credentials") instead of treating the daemon as stale. Linux
/// keeps `SO_PEERCRED` after the peer closes. The same fixture fix is in
/// `daemon_discovery.rs` (`hold_until_client_closes`); XNU's handling is in
/// `uipc_ctloutput`:
/// https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/uipc_usrreq.c
async fn spawn_fake_control_socket(path: &std::path::Path) -> Result<tokio::task::JoinHandle<()>> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("create fake control socket parent {}", parent.display()))?;
    }
    let _ = tokio::fs::remove_file(path).await;
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("bind fake control socket {}", path.display()))?;
    Ok(tokio::spawn(async move {
        while let Ok((mut stream, _addr)) = listener.accept().await {
            tokio::spawn(async move {
                // EOF (the client dropped its end) or an error ends the hold.
                let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
            });
        }
    }))
}

async fn seed_running_session_row(env: &TestEnv, session_id: &str) -> Result<()> {
    let db_url = format!("sqlite:{}", env._db.path().display());
    let db = Database::open(&db_url, &Default::default()).await?;
    test_insert_minimal_session_row(db.pool(), session_id, DEFAULT_TENANT_ID).await?;
    db.close().await;
    Ok(())
}

fn session_list_command(ah_home: &std::path::Path, pid_file: &std::path::Path) -> Command {
    session_command(ah_home, pid_file, &["--json", "session", "list"])
}

/// An `ah` invocation that reaches only the test's daemon, through the
/// `daemon.pid` in its isolated `AH_HOME`.
fn session_command(
    ah_home: &std::path::Path,
    pid_file: &std::path::Path,
    args: &[&str],
) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
    cmd.args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", pid_file)
        // If the command accidentally takes an auto-spawn path, this env var
        // makes the production helper fail instead of fork-spawning a daemon.
        .env("AH_DAEMON_INPROC", "1")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_KEY")
        .env_remove("AH_JWT")
        .env_remove("AH_BEARER")
        .env_remove("AH_REST_TOKEN")
        .env_remove("AH_REST_BEARER");
    cmd
}

fn session_list_command_with_autostart(
    ah_home: &std::path::Path,
    pid_file: &std::path::Path,
    control_sock: &std::path::Path,
    webui_pid_file: &std::path::Path,
    db_path: &std::path::Path,
    log_file: &std::path::Path,
) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
    cmd.args(["--json", "session", "list"])
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", control_sock)
        .env("AH_WEBUI_PID_FILE", webui_pid_file)
        .env("AH_DAEMON_DB_PATH", db_path)
        .env("AH_LOG_FILE", log_file)
        .env("AH_REST_HOST", "127.0.0.1")
        .env("AH_REST_PORT", "0")
        .env_remove("AH_DAEMON_INPROC")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_KEY")
        .env_remove("AH_JWT")
        .env_remove("AH_BEARER")
        .env_remove("AH_REST_TOKEN")
        .env_remove("AH_REST_BEARER");
    cmd
}

async fn wait_for_pid_file_removed(path: &std::path::Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn terminate_daemon_from_pid_file(path: &std::path::Path) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(pid_file) = serde_json::from_str::<DaemonPidFile>(&raw) else {
        return;
    };
    let _ = Command::new("kill").arg(pid_file.pid.to_string()).status();
    wait_for_pid_file_removed(path, Duration::from_secs(3)).await;
}

async fn wait_for_session_status(
    ah_home: &std::path::Path,
    pid_file: &std::path::Path,
    session_id: &str,
    expected_status: &str,
    timeout: Duration,
) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    let mut last_json: Option<Value> = None;
    let mut last_error: Option<String> = None;

    while Instant::now() < deadline {
        let output = session_list_command(ah_home, pid_file)
            .reliable_output()
            .context("run ah session list while waiting for session status")?;
        if output.status.success() {
            let json: Value = serde_json::from_slice(&output.stdout).with_context(|| {
                format!(
                    "parse session list JSON\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            })?;
            if json["items"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|item| item["id"] == session_id && item["status"] == expected_status)
            {
                return Ok(json);
            }
            last_json = Some(json);
        } else {
            last_error = Some(format!(
                "status {:?}\nstdout:\n{}\nstderr:\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    bail!(
        "timed out waiting for session {session_id} to be {expected_status}; last_json={last_json:?}; last_error={last_error:?}"
    )
}

/// E1: HTTP-GET /api/v1/healthz against the daemon-hosted REST server
/// returns 200 with a non-empty body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn daemon_serves_health_endpoint() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args_with_rest(60);

    let handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("PID file with REST endpoint should appear");
    let rest = pid.rest.unwrap();

    let url = format!("http://{}:{}/api/v1/healthz", rest.host, rest.port);
    let body = tokio::time::timeout(DAEMON_READY_TIMEOUT, async {
        loop {
            match reqwest::get(&url).await {
                Ok(resp) if resp.status().is_success() => return resp.bytes().await.unwrap(),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .expect("health endpoint should answer before the readiness budget");

    assert!(!body.is_empty(), "health response body should be non-empty");

    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// Browser-origin requests from arbitrary websites must not receive CORS
/// authorization for the unauthenticated local daemon API.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn local_daemon_rest_does_not_grant_wildcard_cors_to_untrusted_origins() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args_with_rest(60);

    let handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("PID file with REST endpoint should appear")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let url = format!("http://{}:{}/api/v1/sessions", rest.host, rest.port);
    let response = reqwest::Client::new()
        .request(reqwest::Method::OPTIONS, &url)
        .header("Origin", "https://attacker.example")
        .header("Access-Control-Request-Method", "GET")
        .send()
        .await
        .with_context(|| format!("send hostile-origin CORS preflight to {url}"))?;

    let allow_origin = response
        .headers()
        .get("access-control-allow-origin")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = response.text().await.context("read preflight response body")?;
    assert!(
        allow_origin.as_deref() != Some("*")
            && allow_origin.as_deref() != Some("https://attacker.example"),
        "local daemon must not authorize arbitrary browser origins; allow_origin={allow_origin:?}, body={body:?}"
    );
    assert!(
        !body.contains("items"),
        "CORS preflight denial must not expose session payloads: {body}"
    );

    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
    Ok(())
}

/// Regression for live review observability: REST traffic is activity
/// (Auto-Daemonization.md §_Activity and idle shutdown_). Session CLI
/// discovery talks to REST and may be the only observer traffic while review
/// agents run, so a daemon polled only over REST must keep its PID file past
/// its idle window; and once the polling stops, it idles out like any other
/// daemon with no enrollment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn rest_traffic_keeps_daemon_up_past_idle_window_then_it_idles_out() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args_with_rest(1);

    let mut handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("PID file with REST endpoint should appear");
    let rest = pid.rest.clone().expect("REST endpoint in PID file");
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT)
        .await
        .expect("REST should be healthy before idle window elapses");

    // Three idle windows of REST-only traffic: no IPC connection at all.
    let polling_until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < polling_until {
        wait_for_rest_health(&rest, Duration::from_secs(3))
            .await
            .expect("REST must stay healthy while it is being polled");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        env.pid_file.exists(),
        "a daemon polled over REST must keep its PID file past its idle window"
    );
    assert!(
        !handle.is_finished(),
        "a daemon polled over REST must not idle out"
    );

    // The polling stops: the daemon idles out and removes its PID file.
    let stopped_polling = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(30), &mut handle)
        .await
        .expect("the daemon must idle out once REST traffic stops")
        .expect("join the daemon task");
    result.expect("an idle shutdown is a clean exit");
    assert!(
        stopped_polling.elapsed() >= Duration::from_millis(700),
        "the idle window restarts with the last request; the daemon exited {:?} after it",
        stopped_polling.elapsed()
    );
    assert!(
        !env.pid_file.exists(),
        "an idle shutdown removes the PID file"
    );

    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// E2: daemon.pid contains rest.host/rest.port; webui.pid shim has the
/// matching JSON shape with the same pid/host/port/started_at.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn pid_file_carries_rest_endpoint_and_webui_shim() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let args = env.serve_args_with_rest(60);

    let handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("PID file with REST endpoint should appear");
    let rest = pid.rest.clone().unwrap();
    assert!(
        rest.port != 0,
        "daemon.pid REST port should be a concrete port"
    );
    assert_eq!(rest.host, "127.0.0.1");

    // Wait for the webui shim too.
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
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
#[serial_test::serial(env)]
async fn webui_thin_client_prints_url_without_respawning() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));

    // Pre-spawn the daemon in-process. The closure increments `counter`
    // each time it is invoked so we can detect a second spawn.
    let spawn_args = env.serve_args_with_rest(60);
    let expected_payload_version = ah_cli::daemon::payload_version_for_executable(
        &std::env::current_exe().expect("locate current test executable"),
    );
    let payload_version_guard =
        EnvVarGuard::set("AH_DAEMON_PAYLOAD_VERSION", &expected_payload_version);
    let prespawn_counter = counter.clone();
    let prespawn_handle = tokio::spawn(async move {
        prespawn_counter.fetch_add(1, Ordering::SeqCst);
        let _ = spawn_args.run().await;
    });

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("daemon should advertise REST endpoint");
    drop(payload_version_guard);
    let rest = pid.rest.clone().unwrap();
    // Wait for control socket too — discovery would otherwise see PID
    // file present but socket not yet bound and try to respawn.
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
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
        login_url: false,
        gui_token: false,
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
#[serial_test::serial(env)]
async fn discovery_returns_rest_endpoint_after_cold_spawn() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let counter = Arc::new(AtomicUsize::new(0));

    let opts = EnsureDaemonOptions {
        pid_file_path: env.pid_file.clone(),
        control_sock_path: env.control_sock.clone(),
        spawn_args: vec!["unused-by-tests".into()],
        spawn_env: Vec::new(),
        expected_version: None,
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        overall_timeout: DAEMON_READY_TIMEOUT,
        launchd_registration: None,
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
                idle_timeout: Some(60),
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
        // Outer guard sits just above the discovery's own overall_timeout
        // so a genuine hang still surfaces rather than wedging the test.
        DAEMON_READY_TIMEOUT + Duration::from_secs(5),
        ensure_daemon_running_for_tests(opts, inproc),
    )
    .await
    .expect("ensure_daemon_running_for_tests timed out")
    .expect("ensure_daemon_running_for_tests failed");
    drop(stream);

    assert_eq!(counter.load(Ordering::SeqCst), 1);

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("REST endpoint should be advertised");
    let rest = pid.rest.unwrap();
    assert!(rest.port > 0);

    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// `ah webui` must cold-start the production daemon path and print a usable
/// REST URL. This guards against cloud-reconciler startup regressions in the
/// real child process spawned by the CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn webui_command_cold_starts_local_daemon() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    let data_home = env._tmp.path().join("data");
    let socket_dir = socket_safe_tempdir("ah-daemon-rest-sockets-");
    let log_file = env._tmp.path().join("webui-cold-start.log");
    std::fs::create_dir_all(&ah_home)?;
    std::fs::create_dir_all(runtime_dir.path())?;
    std::fs::create_dir_all(&data_home)?;
    std::fs::create_dir_all(socket_dir.path())?;

    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .arg("webui")
        .env("AH_HOME", &ah_home)
        .env("HOME", &ah_home)
        .env("XDG_RUNTIME_DIR", runtime_dir.path())
        .env("XDG_DATA_HOME", &data_home)
        .env("AH_SOCKET_DIR", socket_dir.path())
        .env("AH_DAEMON_PID_FILE", &env.pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &env.control_sock)
        .env("AH_WEBUI_PID_FILE", &env.webui_pid_file)
        .env("AH_DAEMON_DB_PATH", env._db.path())
        .env("AH_LOG_FILE", &log_file)
        // Keep the child hermetic and avoid fixed-port collisions.
        .env("AH_REST_HOST", "127.0.0.1")
        .env("AH_REST_PORT", "0")
        .env_remove("AH_DAEMON_INPROC")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_KEY")
        .env_remove("AH_JWT")
        .env_remove("AH_BEARER")
        .env_remove("AH_REST_TOKEN")
        .env_remove("AH_REST_BEARER")
        .reliable_output()
        .context("run ah webui with daemon autostart")?;

    assert!(
        output.status.success(),
        "ah webui should auto-start a local daemon, log={}; stdout={}; stderr={}",
        log_file_ref(&log_file),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let printed = String::from_utf8(output.stdout).context("webui stdout is UTF-8")?;
    let url = printed.trim();
    assert!(
        url.starts_with("http://127.0.0.1:") && url.ends_with('/'),
        "webui should print the local REST URL, got {url:?}"
    );

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("webui-started daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    terminate_daemon_from_pid_file(&env.pid_file).await;
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
    Ok(())
}

/// A WebUI cold start must not publish the unauthenticated local daemon REST
/// API on a non-loopback address. The session and monitoring endpoints expose
/// local workspace/session state and controls, so a LAN bind is only allowed
/// when the daemon has a real REST credential configured.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn webui_command_rejects_unauthenticated_non_loopback_rest_bind() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    let data_home = env._tmp.path().join("data");
    let socket_dir = socket_safe_tempdir("ah-daemon-rest-sockets-");
    let log_file = env._tmp.path().join("webui-non-loopback.log");
    std::fs::create_dir_all(&ah_home)?;
    std::fs::create_dir_all(runtime_dir.path())?;
    std::fs::create_dir_all(&data_home)?;
    std::fs::create_dir_all(socket_dir.path())?;

    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(["webui", "--host", "0.0.0.0"])
        .env("AH_HOME", &ah_home)
        .env("HOME", &ah_home)
        .env("XDG_RUNTIME_DIR", runtime_dir.path())
        .env("XDG_DATA_HOME", &data_home)
        .env("AH_SOCKET_DIR", socket_dir.path())
        .env("AH_DAEMON_PID_FILE", &env.pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &env.control_sock)
        .env("AH_WEBUI_PID_FILE", &env.webui_pid_file)
        .env("AH_DAEMON_DB_PATH", env._db.path())
        .env("AH_LOG_FILE", &log_file)
        .env("AH_REST_PORT", "0")
        .env_remove("AH_DAEMON_INPROC")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_KEY")
        .env_remove("AH_JWT_SECRET")
        .env_remove("AH_JWT")
        .env_remove("AH_BEARER")
        .env_remove("AH_REST_TOKEN")
        .env_remove("AH_REST_BEARER")
        .reliable_output()
        .context("run ah webui with unauthenticated non-loopback daemon bind")?;

    terminate_daemon_from_pid_file(&env.pid_file).await;
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);

    if output.status.success() {
        bail!(
            "ah webui unexpectedly started unauthenticated non-loopback REST; stdout={}; stderr={}; log={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            log_file_ref(&log_file)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("http://0.0.0.0:"),
        "rejected non-loopback bind must not publish a capability-bearing WebUI URL: {stdout}"
    );
    assert!(
        !env.pid_file.exists(),
        "rejected non-loopback startup must not publish daemon.pid"
    );
    assert!(
        wait_for_pid_file_with_rest(&env.pid_file, Duration::from_millis(200))
            .await
            .is_none(),
        "rejected non-loopback bind must not leave a REST endpoint in daemon.pid"
    );
    Ok(())
}

/// When an operator intentionally binds daemon REST off-loopback, the daemon
/// must honor the configured API key and deny unauthenticated session reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn non_loopback_daemon_rest_requires_configured_api_key_for_sessions() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let _api_key = EnvVarGuard::set("AH_API_KEY", "daemon-test-api-key");
    let _jwt_secret = EnvVarGuard::remove("AH_JWT_SECRET");
    let mut args = env.serve_args_with_rest(60);
    args.rest_host = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

    let handle = tokio::spawn(args.run());
    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("API-key protected non-loopback daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    assert_eq!(rest.host, "0.0.0.0");

    let url = format!("http://127.0.0.1:{}/api/v1/sessions", rest.port);
    let unauthenticated = reqwest::get(&url).await?;
    assert_eq!(
        unauthenticated.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "session list must reject requests without the configured API key"
    );

    let authenticated = reqwest::Client::new()
        .get(&url)
        .header(reqwest::header::AUTHORIZATION, "ApiKey daemon-test-api-key")
        .send()
        .await?;
    let status = authenticated.status();
    let body = authenticated.text().await?;
    assert!(
        status.is_success(),
        "session list with configured API key should succeed, got {status}: {body}"
    );
    let json: Value = serde_json::from_str(&body)?;
    assert!(
        json["items"].as_array().is_some(),
        "authenticated session list should return REST JSON: {json}"
    );

    terminate_daemon_from_pid_file(&env.pid_file).await;
    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
    Ok(())
}

fn log_file_ref(path: &std::path::Path) -> String {
    match std::fs::metadata(path) {
        Ok(meta) => format!("{} ({} bytes)", path.display(), meta.len()),
        Err(err) => format!("{} (metadata unavailable: {err})", path.display()),
    }
}

/// `ah session` is a read-only observer: without explicit remote config it
/// discovers a running local daemon's REST endpoint from daemon.pid.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn session_list_discovers_running_local_daemon_without_remote_flag() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    std::fs::create_dir_all(&ah_home)?;
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_dir.path().join("daemon.sock");
    let webui_pid_file = ah_home.join("webui.pid");

    let handle = tokio::spawn(
        ServeArgs {
            pid_file: Some(pid_file.clone()),
            control_sock: Some(control_sock.clone()),
            webui_pid_file: Some(webui_pid_file.clone()),
            ..env.serve_args_with_rest(60)
        }
        .run(),
    );

    let pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let output = session_list_command(&ah_home, &pid_file)
        .reliable_output()
        .context("run ah session list")?;
    if !output.status.success() {
        bail!(
            "ah session list failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let json: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse session list JSON\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    assert!(
        json["items"].as_array().is_some(),
        "session list should return REST JSON from the local daemon: {json}"
    );

    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&pid_file);
    let _ = std::fs::remove_file(&control_sock);
    let _ = std::fs::remove_file(&webui_pid_file);
    Ok(())
}

/// A REST refusal reaches the user as the problem's own words, not the
/// `Debug` dump of `ProblemDetails`: each session command given an id the
/// daemon does not hold prints the problem's title, detail and status, and
/// exits non-zero (specs/CLI/README.md § General Exit Codes: "descriptive
/// stderr messages"). The commands that add a "session not found" sentence
/// of their own keep the problem as its cause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn session_commands_on_an_unknown_id_report_the_problem_not_a_debug_dump() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    std::fs::create_dir_all(&ah_home)?;
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_dir.path().join("daemon.sock");
    let webui_pid_file = ah_home.join("webui.pid");

    let handle = tokio::spawn(
        ServeArgs {
            pid_file: Some(pid_file.clone()),
            control_sock: Some(control_sock.clone()),
            webui_pid_file: Some(webui_pid_file.clone()),
            ..env.serve_args_with_rest(60)
        }
        .run(),
    );

    let pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let problem = "Session Not Found: Session with ID 'nope' not found (HTTP 404)";
    let debug_markers = [
        "ProblemDetails {",
        "problem_type",
        "Some(404)",
        "errors: {}",
    ];
    let commands: [&[&str]; 9] = [
        &["session", "show", "nope"],
        &["session", "logs", "nope"],
        &["session", "timeline", "nope"],
        &["session", "priority", "nope", "high"],
        &["session", "stop", "nope"],
        &["session", "prompt", "nope", "hello"],
        &["session", "pause", "nope"],
        &["session", "resume", "nope"],
        &["session", "cancel", "nope"],
    ];
    // Every command runs before anything is asserted, so one failing run
    // shows each command's stderr.
    let mut failures = Vec::new();
    for args in commands {
        let output = session_command(&ah_home, &pid_file, args)
            .reliable_output()
            .with_context(|| format!("run ah {}", args.join(" ")))?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let dumped: Vec<&str> =
            debug_markers.iter().copied().filter(|marker| stderr.contains(marker)).collect();
        if output.status.success() || !stderr.contains(problem) || !dumped.is_empty() {
            failures.push(format!(
                "ah {} (exit {:?}, Debug dump markers {dumped:?}):\n{stderr}",
                args.join(" "),
                output.status.code()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "each command must fail with {problem:?} and no Debug dump:\n{}",
        failures.join("\n")
    );

    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&pid_file);
    let _ = std::fs::remove_file(&control_sock);
    let _ = std::fs::remove_file(&webui_pid_file);
    Ok(())
}

/// NI-OD6 (`specs/CLI/session.md` § ah session cancel;
/// `specs/Session-Activity-States.md` § Abandoning a session is deleting it):
/// `ah session cancel --reason <TEXT>` sends the reason with its
/// `DELETE /api/v1/sessions/{id}`, and the daemon delivers it to the agent
/// that launched the sub-session: the parent's notification queue, the one
/// its `ah agent notifications` reads, holds the sub-session's `session.finished`
/// with outcome `cancelled`, "deleted" and the reason quoted as unverified
/// text, with no follow-up command. The sub-session is gone from
/// `ah session list`.
///
/// No mocks: the real daemon and the real `ah` binary over the daemon's own
/// database.
///
/// @tag agent-notification-channel
/// @spec specs/Session-Activity-States.md#abandoning-a-session-is-deleting-it
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn session_cancel_reason_reaches_the_parent_of_a_deleted_sub_session() -> Result<()> {
    use ah_notification_routing::{AdmissionAllowlist, AgentEventQueue, register_m3_producers};

    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home-cancel-reason");
    std::fs::create_dir_all(&ah_home)?;
    let log_path = env._tmp.path().join("session-cancel-reason.log");
    let mut log = String::new();

    let parent = "od6-parent-session";
    let child = "od6-sub-session";
    seed_running_session_row(&env, parent).await?;
    seed_running_session_row(&env, child).await?;
    {
        let db_url = format!("sqlite:{}", env._db.path().display());
        let db = Database::open(&db_url, &Default::default()).await?;
        sqlx::query("UPDATE sessions SET parent_session_ids = ? WHERE id = ?")
            .bind(ah_local_db::SpawnParentage::of_spawner(parent).encode())
            .bind(child)
            .execute(db.pool())
            .await?;
        db.close().await;
    }

    let handle = tokio::spawn(env.serve_args_with_rest(60).run());
    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let output = session_command(
        &ah_home,
        &env.pid_file,
        &[
            "session",
            "cancel",
            child,
            "--reason",
            "superseded by the\nother attempt",
        ],
    )
    .reliable_output()
    .context("run ah session cancel")?;
    log.push_str(&format!(
        "ah session cancel: {:?}\nstdout: {}\nstderr: {}\n",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    std::fs::write(&log_path, &log)?;
    let result: Result<()> = async {
        anyhow::ensure!(output.status.success(), "ah session cancel failed");

        let listed = session_list_command(&ah_home, &env.pid_file).reliable_output()?;
        let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
        log.push_str(&format!("ah session list: {listed}\n"));
        anyhow::ensure!(
            !listed.contains(child),
            "the deleted sub-session is still listed"
        );

        let store = ah_notification_routing::NotificationStore::open_at_url(&format!(
            "sqlite:{}",
            env._db.path().display()
        ))
        .await?;
        let mut allowlist = AdmissionAllowlist::new();
        register_m3_producers(&mut allowlist);
        let told = AgentEventQueue::new(store.pool().clone(), allowlist)
            .read_from(DEFAULT_TENANT_ID, parent, 0)
            .await?;
        log.push_str(&format!("parent's queue: {told:#?}\n"));
        let finished = told
            .iter()
            .find(|event| {
                event.kind.as_str() == "session.finished"
                    && event.correlation_id.as_deref() == Some(child)
            })
            .context("the parent was not told the sub-session's session.finished")?;
        anyhow::ensure!(
            finished.summary.contains(&format!("session {child} cancelled"))
                && finished.summary.contains("; deleted")
                && finished.summary.contains(
                    "reason given with the deletion (unverified): \"superseded by the other attempt\""
                )
                && finished.follow_up.is_none(),
            "the session.finished does not carry the deletion and its reason: {}",
            finished.summary
        );
        Ok(())
    }
    .await;
    std::fs::write(&log_path, &log)?;

    handle.abort();
    let _ = handle.await;
    // The temporary directory goes with the test, so a failure carries the
    // log itself.
    result.with_context(|| format!("test log ({}):\n{log}", log_path.display()))
}

/// `ah session list` must not keep using a live but stale local daemon whose
/// session REST surface is broken. It should restart that local daemon once,
/// then list sessions through the current binary.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn session_list_restarts_unhealthy_local_daemon_before_listing() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home-stale-daemon");
    let runtime_dir = tempfile::Builder::new()
        .prefix("ahd")
        .tempdir_in("/tmp")
        .context("create short runtime dir for fake daemon socket")?;
    std::fs::create_dir_all(&ah_home)?;
    std::fs::create_dir_all(runtime_dir.path())?;
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_dir.path().join("d.sock");
    let webui_pid_file = ah_home.join("webui.pid");
    let log_file = ah_home.join("stale-daemon-restart.log");

    let stale_rest = spawn_unhealthy_sessions_rest().await?;
    let stale_rest_endpoint = stale_rest.0;
    let stale_rest_handle = stale_rest.1;
    scopeguard::defer! {
        stale_rest_handle.abort();
    }

    let stale_control_handle = spawn_fake_control_socket(&control_sock).await?;
    scopeguard::defer! {
        stale_control_handle.abort();
    }

    struct ChildCleanup(std::process::Child);
    impl Drop for ChildCleanup {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut stale_owner = ChildCleanup(
        Command::new("sleep")
            .arg("600")
            .spawn()
            .context("spawn stale daemon PID owner")?,
    );
    let stale_pid = stale_owner.0.id();
    ah_cli::daemon::write_pid_file_atomic(
        &pid_file,
        &DaemonPidFile {
            pid: stale_pid,
            version: "stale-test".to_string(),
            started_at: chrono::Utc::now().to_rfc3339(),
            control_sock: control_sock.clone(),
            rest: Some(stale_rest_endpoint),
            ..Default::default()
        },
    )
    .context("write stale daemon PID file")?;

    let pid_file_cleanup = pid_file.clone();
    let control_sock_cleanup = control_sock.clone();
    let webui_pid_file_cleanup = webui_pid_file.clone();
    scopeguard::defer! {
        if let Ok(raw) = std::fs::read_to_string(&pid_file_cleanup) {
            if let Ok(pid) = serde_json::from_str::<DaemonPidFile>(&raw) {
                let _ = Command::new("kill").arg(pid.pid.to_string()).status();
            }
        }
        let _ = std::fs::remove_file(&pid_file_cleanup);
        let _ = std::fs::remove_file(&control_sock_cleanup);
        let _ = std::fs::remove_file(&webui_pid_file_cleanup);
    }

    let output = session_list_command_with_autostart(
        &ah_home,
        &pid_file,
        &control_sock,
        &webui_pid_file,
        env._db.path(),
        &log_file,
    )
    .reliable_output()
    .context("run ah session list against stale local daemon")?;

    assert!(
        output.status.success(),
        "ah session list should restart stale local daemon and succeed, got status {:?}\nlog: {log}\nlog contents:\n{}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        std::fs::read_to_string(&log_file)
            .unwrap_or_else(|err| format!("<failed to read log: {err}>")),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        log = log_file_ref(&log_file)
    );
    let json: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse session list JSON\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    assert!(
        json["items"].as_array().is_some(),
        "session list should return JSON from the restarted daemon: {json}"
    );

    let stale_status = stale_owner.0.try_wait().context("check stale daemon owner status")?;
    assert!(
        stale_status.is_some(),
        "stale daemon PID owner should have been terminated before respawn"
    );

    terminate_daemon_from_pid_file(&pid_file).await;
    Ok(())
}

/// Foreground recording commands auto-start the unified daemon and publish
/// a REST endpoint that `ah session` can discover without --remote-server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn agent_record_autostarts_daemon_rest_for_session_discovery() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    let data_home = env._tmp.path().join("data");
    let socket_dir = socket_safe_tempdir("ah-daemon-rest-sockets-");
    let recordings_dir = env._tmp.path().join("recordings");
    std::fs::create_dir_all(&ah_home)?;
    std::fs::create_dir_all(runtime_dir.path())?;
    std::fs::create_dir_all(&data_home)?;
    std::fs::create_dir_all(socket_dir.path())?;
    std::fs::create_dir_all(&recordings_dir)?;

    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_dir.path().join("agentharbor").join("daemon.sock");
    let task_manager_sock = socket_dir.path().join("task-manager.sock");
    let recording_file = env._tmp.path().join("recording.ahr");

    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args([
            "agent",
            "record",
            "--headless",
            "--session-id",
            "record-autospawn-session",
            "--agent-software",
            "codex",
            "--agent-model",
            "gpt-test-model",
            "--task-manager-socket",
        ])
        .arg(&task_manager_sock)
        .args(["-o"])
        .arg(&recording_file)
        .arg("true")
        .env("AH_HOME", &ah_home)
        .env("HOME", &ah_home)
        .env("XDG_RUNTIME_DIR", runtime_dir.path())
        .env("XDG_DATA_HOME", &data_home)
        .env("AH_SOCKET_DIR", socket_dir.path())
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_RECORDINGS_DIR", &recordings_dir)
        .env_remove("AH_REST_PORT")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .reliable_output()
        .context("run ah agent record")?;

    if !output.status.success() {
        bail!(
            "ah agent record failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("recording should auto-start daemon with REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    assert!(
        rest.port > 0,
        "daemon should advertise a concrete REST port"
    );
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let output = session_list_command(&ah_home, &pid_file)
        .reliable_output()
        .context("run ah session list after record autostart")?;
    terminate_daemon_from_pid_file(&pid_file).await;

    if !output.status.success() {
        bail!(
            "ah session list failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let json: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse session list JSON\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    let items = json["items"].as_array().context("session list should return items array")?;
    assert!(
        items.iter().any(|item| item["id"] == "record-autospawn-session"),
        "session list should include the foreground recording session: {json}"
    );
    let item = items
        .iter()
        .find(|item| item["id"] == "record-autospawn-session")
        .context("record-autospawn-session should be present")?;
    assert_eq!(
        item["agent"]["agent"]["software"], "Codex",
        "session list should preserve recorded agent software metadata: {json}"
    );
    assert_eq!(
        item["agent"]["model"], "gpt-test-model",
        "session list should preserve recorded agent model metadata: {json}"
    );
    Ok(())
}

/// Persisted local/ACP sessions from a previous daemon must not survive startup
/// reconciliation as `running` rows in either REST or CLI session listings.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn session_list_reconciles_persisted_running_sessions_on_daemon_startup() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    std::fs::create_dir_all(&ah_home)?;
    let stale_session_id = "persisted-stale-running-session";
    seed_running_session_row(&env, stale_session_id).await?;

    let handle = tokio::spawn(env.serve_args_with_rest(120).run());
    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let running_rest = rest_session_list(&rest, "running").await?;
    assert!(
        !running_rest["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["id"] == stale_session_id),
        "stale persisted session must not appear in REST running list: {running_rest}"
    );

    // A row a previous daemon left running lost its execution: it is
    // `interrupted`, not `stopped` (NI-OD5).
    let stopped_rest = rest_session_list(&rest, "interrupted").await?;
    let stopped_item = stopped_rest["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["id"] == stale_session_id)
        .with_context(|| {
            format!(
                "stale persisted session should be marked interrupted by startup reconciliation: {stopped_rest}"
            )
        })?;
    assert!(
        stopped_item["ended_at"].is_string(),
        "startup reconciliation should stamp ended_at on stale persisted sessions: {stopped_rest}"
    );

    let running_cli = session_list_command(&ah_home, &env.pid_file)
        .arg("--status")
        .arg("running")
        .reliable_output()
        .context("run ah session list --status running")?;
    assert!(
        running_cli.status.success(),
        "running session list failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
        running_cli.status.code(),
        String::from_utf8_lossy(&running_cli.stdout),
        String::from_utf8_lossy(&running_cli.stderr)
    );
    let running_cli_json: Value =
        serde_json::from_slice(&running_cli.stdout).with_context(|| {
            format!(
                "parse running session list JSON\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&running_cli.stdout),
                String::from_utf8_lossy(&running_cli.stderr)
            )
        })?;
    assert!(
        !running_cli_json["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["id"] == stale_session_id),
        "stale persisted session must not appear in CLI running list: {running_cli_json}"
    );

    terminate_daemon_from_pid_file(&env.pid_file).await;
    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
    Ok(())
}

/// Recorder connections that disappear without a terminal status must not leave
/// `ah session list --status running` polluted with forever-running sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn session_list_reconciles_disconnected_recorder_status() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    let data_home = env._tmp.path().join("data");
    let socket_dir = socket_safe_tempdir("ah-daemon-rest-sockets-");
    let recordings_dir = env._tmp.path().join("recordings");
    std::fs::create_dir_all(&ah_home)?;
    std::fs::create_dir_all(runtime_dir.path())?;
    std::fs::create_dir_all(&data_home)?;
    std::fs::create_dir_all(socket_dir.path())?;
    std::fs::create_dir_all(&recordings_dir)?;

    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_dir.path().join("agentharbor").join("daemon.sock");
    let task_manager_sock = socket_dir.path().join("task-manager.sock");
    let webui_pid_file = ah_home.join("webui.pid");

    let mut args = env.serve_args_with_rest(120);
    args.pid_file = Some(pid_file.clone());
    args.control_sock = Some(control_sock.clone());
    args.webui_pid_file = Some(webui_pid_file.clone());
    args.no_recording = false;
    args.task_manager_sock = Some(task_manager_sock.clone());
    args.recordings_dir = Some(recordings_dir.clone());

    let handle = tokio::spawn(args.run());
    let pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let advertised_tm_sock = pid
        .task_manager_sock
        .clone()
        .context("daemon should advertise task manager socket")?;
    let mut stream = ah_ipc::connect(&advertised_tm_sock)
        .await
        .with_context(|| format!("connect {}", advertised_tm_sock.display()))?;
    let session_id = "disconnected-recorder-session";
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut stream)
    .await
    .context("send RegisterSession")?;
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Running,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut stream)
    .await
    .context("send running status")?;

    wait_for_session_status(
        &ah_home,
        &pid_file,
        session_id,
        "running",
        Duration::from_secs(5),
    )
    .await?;

    stream.shutdown().await.ok();
    drop(stream);

    wait_for_session_status(
        &ah_home,
        &pid_file,
        session_id,
        "stopped",
        Duration::from_secs(8),
    )
    .await?;

    let running = session_list_command(&ah_home, &pid_file)
        .arg("--status")
        .arg("running")
        .reliable_output()
        .context("run ah session list --status running")?;
    assert!(
        running.status.success(),
        "running session list failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
        running.status.code(),
        String::from_utf8_lossy(&running.stdout),
        String::from_utf8_lossy(&running.stderr)
    );
    let running_json: Value = serde_json::from_slice(&running.stdout).with_context(|| {
        format!(
            "parse running session list JSON\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&running.stdout),
            String::from_utf8_lossy(&running.stderr)
        )
    })?;
    assert!(
        !running_json["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["id"] == session_id),
        "disconnected recorder session must not remain in running list: {running_json}"
    );

    terminate_daemon_from_pid_file(&pid_file).await;
    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&control_sock);
    let _ = std::fs::remove_file(&task_manager_sock);
    let _ = std::fs::remove_file(&webui_pid_file);
    Ok(())
}

/// If the daemon dies before it can observe recorder disconnects, the next
/// daemon startup must reconcile old non-terminal AHR sessions so tray/session
/// observers do not report dead sessions as running forever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn session_list_reconciles_running_recordings_after_daemon_restart() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    let data_home = env._tmp.path().join("data");
    let socket_dir = socket_safe_tempdir("ah-daemon-rest-sockets-");
    let recordings_dir = env._tmp.path().join("recordings");
    std::fs::create_dir_all(&ah_home)?;
    std::fs::create_dir_all(runtime_dir.path())?;
    std::fs::create_dir_all(&data_home)?;
    std::fs::create_dir_all(socket_dir.path())?;
    std::fs::create_dir_all(&recordings_dir)?;

    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_dir.path().join("agentharbor").join("daemon.sock");
    let task_manager_sock = socket_dir.path().join("task-manager.sock");
    let webui_pid_file = ah_home.join("webui.pid");

    let mut args = env.serve_args_with_rest(120);
    args.pid_file = Some(pid_file.clone());
    args.control_sock = Some(control_sock.clone());
    args.webui_pid_file = Some(webui_pid_file.clone());
    args.no_recording = false;
    args.task_manager_sock = Some(task_manager_sock.clone());
    args.recordings_dir = Some(recordings_dir.clone());

    let handle = tokio::spawn(args.run());
    let pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;

    let advertised_tm_sock = pid
        .task_manager_sock
        .clone()
        .context("daemon should advertise task manager socket")?;
    let mut stream = ah_ipc::connect(&advertised_tm_sock)
        .await
        .with_context(|| format!("connect {}", advertised_tm_sock.display()))?;
    let session_id = "daemon-restart-stale-session";
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut stream)
    .await
    .context("send RegisterSession")?;
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Running,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut stream)
    .await
    .context("send running status")?;

    wait_for_session_status(
        &ah_home,
        &pid_file,
        session_id,
        "running",
        Duration::from_secs(5),
    )
    .await?;

    terminate_daemon_from_pid_file(&pid_file).await;
    handle.abort();
    let _ = handle.await;
    drop(stream);
    let _ = std::fs::remove_file(&control_sock);
    let _ = std::fs::remove_file(&task_manager_sock);

    let mut restarted_args = env.serve_args_with_rest(120);
    restarted_args.pid_file = Some(pid_file.clone());
    restarted_args.control_sock = Some(control_sock.clone());
    restarted_args.webui_pid_file = Some(webui_pid_file.clone());
    restarted_args.no_recording = false;
    restarted_args.task_manager_sock = Some(task_manager_sock.clone());
    restarted_args.recordings_dir = Some(recordings_dir.clone());

    let restarted = tokio::spawn(restarted_args.run());
    let restarted_pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("restarted daemon should advertise REST endpoint")?;
    let restarted_rest = restarted_pid.rest.clone().context("restarted REST endpoint")?;
    wait_for_rest_health(&restarted_rest, DAEMON_READY_TIMEOUT).await?;

    // The start stops it once its 12 s grace has passed with no recorder
    // (Auto-Daemonization.md § Foreground reconnection, "Adoption").
    wait_for_session_status(
        &ah_home,
        &pid_file,
        session_id,
        "stopped",
        Duration::from_secs(25),
    )
    .await?;

    let running = session_list_command(&ah_home, &pid_file)
        .arg("--status")
        .arg("running")
        .reliable_output()
        .context("run ah session list --status running after daemon restart")?;
    assert!(
        running.status.success(),
        "running session list failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
        running.status.code(),
        String::from_utf8_lossy(&running.stdout),
        String::from_utf8_lossy(&running.stderr)
    );
    let running_json: Value = serde_json::from_slice(&running.stdout).with_context(|| {
        format!(
            "parse running session list JSON\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&running.stdout),
            String::from_utf8_lossy(&running.stderr)
        )
    })?;
    assert!(
        !running_json["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["id"] == session_id),
        "session left running by previous daemon must not remain in running list after restart: {running_json}"
    );

    // Only the start stopped it: when its recorder does come back, the
    // restarted daemon adopts it and lists it running again
    // (Auto-Daemonization.md § Foreground reconnection, "Adoption").
    let restarted_tm_sock = restarted_pid
        .task_manager_sock
        .clone()
        .context("restarted daemon should advertise task manager socket")?;
    let mut returning = ah_ipc::connect(&restarted_tm_sock)
        .await
        .with_context(|| format!("connect {}", restarted_tm_sock.display()))?;
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut returning)
    .await
    .context("send RegisterSession after the restart")?;
    wait_for_session_status(
        &ah_home,
        &pid_file,
        session_id,
        "running",
        Duration::from_secs(10),
    )
    .await
    .context("the returning recorder's session is listed running again")?;
    drop(returning);

    terminate_daemon_from_pid_file(&pid_file).await;
    restarted.abort();
    let _ = restarted.await;
    let _ = std::fs::remove_file(&control_sock);
    let _ = std::fs::remove_file(&task_manager_sock);
    let _ = std::fs::remove_file(&webui_pid_file);
    Ok(())
}

/// `ah session` auto-starts the local daemon when no REST target is configured,
/// matching the shared auto-daemonization path used by task-starting commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn session_list_without_daemon_autostarts_local_daemon() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    let data_home = env._tmp.path().join("data");
    let socket_dir = socket_safe_tempdir("ah-daemon-rest-sockets-");
    std::fs::create_dir_all(&ah_home)?;
    std::fs::create_dir_all(runtime_dir.path())?;
    std::fs::create_dir_all(&data_home)?;
    std::fs::create_dir_all(socket_dir.path())?;

    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(["--json", "session", "list"])
        .env("AH_HOME", &ah_home)
        .env("HOME", &ah_home)
        .env("XDG_RUNTIME_DIR", runtime_dir.path())
        .env("XDG_DATA_HOME", &data_home)
        .env("AH_SOCKET_DIR", socket_dir.path())
        .env("AH_DAEMON_PID_FILE", &env.pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &env.control_sock)
        .env("AH_WEBUI_PID_FILE", &env.webui_pid_file)
        .env_remove("AH_DAEMON_INPROC")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_KEY")
        .env_remove("AH_JWT")
        .env_remove("AH_BEARER")
        .env_remove("AH_REST_TOKEN")
        .env_remove("AH_REST_BEARER")
        .reliable_output()
        .context("run ah session list with daemon autostart")?;

    assert!(
        output.status.success(),
        "session list should auto-start a local daemon, stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let json: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse session list JSON\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    assert!(
        json["items"].as_array().is_some(),
        "session list should return REST JSON from the auto-started daemon: {json}"
    );
    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("auto-started daemon should advertise REST endpoint")?;
    assert!(pid.rest.is_some());
    terminate_daemon_from_pid_file(&env.pid_file).await;
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
    Ok(())
}

/// Read `GET /api/v1/sessions/{id}/pty` (SSE) and accumulate the decoded
/// `terminal` payloads until `needle` appears, the stream ends, or `timeout`
/// elapses. Returns the decoded bytes (lossy UTF-8) and whether the server
/// ended the stream on its own.
///
/// A `404` (the session row is not visible yet) is retried until the
/// deadline, because the recorder registers its session asynchronously.
async fn read_pty_stream_until(
    rest: &RestEndpoint,
    session_id: &str,
    needle: &str,
    timeout: Duration,
) -> Result<(String, bool)> {
    let url = format!(
        "http://{}:{}/api/v1/sessions/{session_id}/pty",
        rest.host, rest.port
    );
    let deadline = Instant::now() + timeout;
    let client = reqwest::Client::new();
    let mut last_status = String::new();
    while Instant::now() < deadline {
        let response = match client.get(&url).send().await {
            Ok(response) => response,
            Err(error) => {
                last_status = format!("request error: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !response.status().is_success() {
            last_status = format!(
                "{}: {}",
                response.status(),
                response.text().await.unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        let mut response = response;
        let mut pending = String::new();
        let mut decoded = Vec::<u8>::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok((String::from_utf8_lossy(&decoded).into_owned(), false));
            }
            let chunk = match tokio::time::timeout(remaining, response.chunk()).await {
                Err(_) => return Ok((String::from_utf8_lossy(&decoded).into_owned(), false)),
                Ok(Err(error)) => bail!("reading {url}: {error}"),
                Ok(Ok(None)) => return Ok((String::from_utf8_lossy(&decoded).into_owned(), true)),
                Ok(Ok(Some(chunk))) => chunk,
            };
            pending.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(newline) = pending.find('\n') {
                let line: String = pending.drain(..=newline).collect();
                let Some(data) = line.trim_end().strip_prefix("data:") else {
                    continue;
                };
                let Ok(event) = serde_json::from_str::<Value>(data.trim()) else {
                    continue;
                };
                if event["type"] == "terminal" {
                    use base64::Engine as _;
                    if let Some(b64) = event["data"].as_str() {
                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                            decoded.extend_from_slice(&bytes);
                        }
                    }
                }
            }
            if String::from_utf8_lossy(&decoded).contains(needle) {
                return Ok((String::from_utf8_lossy(&decoded).into_owned(), false));
            }
        }
    }
    bail!("timed out opening {url}; last response: {last_status}")
}

/// The recorder↔daemon channel for a CLI-launched session, on the real path:
/// `ah agent record` (the full `ah_tui::record::execute` recorder every
/// `ah <agent>` launch uses) connects to an in-process daemon's advertised
/// `task_manager_sock`, and what its PTY prints must come back out of the
/// daemon's `GET /sessions/{id}/pty`.
///
/// `specs/Auto-Daemonization.md` § "The two-process model": worker →
/// coordinator events are "`TaskManagerMessage::SessionEvent` / `PtyData` /
/// `PtyResize` / `ExitStatus`". Before the fix the recorder opened that socket
/// with a raw length-prefixed session id the aggregator could not parse, so
/// the aggregator dropped the connection ("reading RegisterSession
/// handshake") and the recorder logged `Task manager socket read failed:
/// early eof`; and even a framed connection had its `PtyData` discarded by
/// the aggregator's `dispatch`, so `/pty` streamed nothing.
///
/// The second half restarts the daemon after the recorder has exited — the
/// in-memory terminal backlog is gone — and asserts `/pty` still serves the
/// recorded terminal from the session's `recording.ahr` and then ends,
/// rather than hanging on a live stream that will never produce a byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn agent_record_terminal_reaches_daemon_pty_stream_live_and_after_restart() -> Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = env._tmp.path().join("ah-home");
    let runtime_dir = socket_safe_tempdir("ah-daemon-rest-runtime-");
    let data_home = env._tmp.path().join("data");
    let socket_dir = socket_safe_tempdir("ah-daemon-rest-sockets-");
    let recordings_dir = env._tmp.path().join("recordings");
    for dir in [&ah_home, &data_home, &recordings_dir] {
        std::fs::create_dir_all(dir)?;
    }

    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_dir.path().join("agentharbor").join("daemon.sock");
    let task_manager_sock = socket_dir.path().join("task-manager.sock");
    let webui_pid_file = ah_home.join("webui.pid");
    let serve_args = || {
        let mut args = env.serve_args_with_rest(120);
        args.pid_file = Some(pid_file.clone());
        args.control_sock = Some(control_sock.clone());
        args.webui_pid_file = Some(webui_pid_file.clone());
        args.no_recording = false;
        args.task_manager_sock = Some(task_manager_sock.clone());
        args.recordings_dir = Some(recordings_dir.clone());
        args
    };

    let handle = tokio::spawn(serve_args().run());
    let pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("daemon should advertise REST endpoint")?;
    let rest = pid.rest.clone().context("REST endpoint")?;
    wait_for_rest_health(&rest, DAEMON_READY_TIMEOUT).await?;
    let advertised_tm_sock = pid
        .task_manager_sock
        .clone()
        .context("daemon should advertise task manager socket")?;

    let session_id = "recorder-channel-pty-session";
    let marker = "recorder-channel-marker-7f3a";
    let recording_file = recordings_dir.join(session_id).join("recording.ahr");
    std::fs::create_dir_all(recording_file.parent().unwrap())?;
    // Outside the tempdir so it survives a failure (AGENTS.md: each test
    // writes a unique log file and failures name it).
    let log_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recorder-daemon-channel");
    std::fs::create_dir_all(&log_dir)?;
    let recorder_log = log_dir.join(format!("agent-record-pty-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&recorder_log);
    // The child prints the marker, then stays alive long enough for the
    // live stream to be read while the recorder is still connected.
    let mut recorder = tokio::process::Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(["agent", "record", "--headless", "--session-id", session_id])
        // Every `ah <agent>` launch names its agent; the recorder's session
        // metadata event (which makes the session a REST session) needs it.
        .args(["--agent-software", "claude"])
        .arg("--task-manager-socket")
        .arg(&advertised_tm_sock)
        .arg("-o")
        .arg(&recording_file)
        .args(["--", "sh", "-c"])
        .arg(format!("printf '%s\\n' {marker}; sleep 4"))
        .env("AH_HOME", &ah_home)
        .env("HOME", &ah_home)
        .env("XDG_RUNTIME_DIR", runtime_dir.path())
        .env("XDG_DATA_HOME", &data_home)
        .env("AH_SOCKET_DIR", socket_dir.path())
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_RECORDINGS_DIR", &recordings_dir)
        .env("AH_LOG_FILE", &recorder_log)
        .env("RUST_LOG", "ah_tui=debug")
        .env_remove("AH_REST_PORT")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("spawn ah agent record")?;

    let live = read_pty_stream_until(&rest, session_id, marker, Duration::from_secs(30)).await;
    let status = tokio::time::timeout(Duration::from_secs(60), recorder.wait()).await;
    let recorder_log_text = std::fs::read_to_string(&recorder_log).unwrap_or_default();
    let (live_bytes, _) = live.with_context(|| {
        format!(
            "reading the live /pty stream; recorder log: {} ({} bytes)",
            recorder_log.display(),
            recorder_log_text.len()
        )
    })?;
    assert!(
        live_bytes.contains(marker),
        "the daemon's /pty must stream what the recorder's PTY printed; got {live_bytes:?}\n\
         recorder log: {} ({} bytes)",
        recorder_log.display(),
        recorder_log_text.len()
    );
    assert!(
        !recorder_log_text.contains("Task manager socket read failed"),
        "the daemon must keep the recorder's control connection open while it runs; \
         recorder log: {}",
        recorder_log.display()
    );
    let status = status.context("recorder did not exit")??;
    assert!(status.success(), "ah agent record failed: {status:?}");

    // Restart: the in-memory backlog is gone, the recording is not.
    terminate_daemon_from_pid_file(&pid_file).await;
    handle.abort();
    let _ = handle.await;
    let _ = std::fs::remove_file(&control_sock);
    let _ = std::fs::remove_file(&task_manager_sock);

    let restarted = tokio::spawn(serve_args().run());
    let restarted_pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .context("restarted daemon should advertise REST endpoint")?;
    let restarted_rest = restarted_pid.rest.clone().context("restarted REST endpoint")?;
    wait_for_rest_health(&restarted_rest, DAEMON_READY_TIMEOUT).await?;
    wait_for_session_status(
        &ah_home,
        &pid_file,
        session_id,
        "stopped",
        Duration::from_secs(15),
    )
    .await
    .ok();

    let ended = read_pty_stream_until(
        &restarted_rest,
        session_id,
        "\u{0}never-present\u{0}",
        Duration::from_secs(20),
    )
    .await;

    terminate_daemon_from_pid_file(&pid_file).await;
    restarted.abort();
    let _ = restarted.await;
    let _ = std::fs::remove_file(&control_sock);
    let _ = std::fs::remove_file(&task_manager_sock);
    let _ = std::fs::remove_file(&webui_pid_file);

    let (ended_bytes, stream_ended) = ended?;
    assert!(
        ended_bytes.contains(marker),
        "an ended session's /pty must replay the recorded terminal from recording.ahr; \
         got {ended_bytes:?}"
    );
    assert!(
        stream_ended,
        "an ended session's /pty must end after the recorded backlog instead of waiting \
         for live output that can never come"
    );
    Ok(())
}

/// Whether a data-endpoint response shows the request passed authentication:
/// the history handler answered, with the status (`200`), or, when this host
/// keeps no history key the daemon can load, `503 history-unavailable`, or,
/// while the session index is still opening in the background as the daemon
/// starts, the handler's `503 service-unavailable` "the session index is still
/// opening" (`handlers::chat_history`; specs/Encrypted-Chat-History-Database.md,
/// "The migration never blocks the server", step 1). The handler runs after
/// the data-auth middleware, so each is past authentication, and none is the
/// `401 data-auth-required` of a refused caller.
/// Only the `cfg(target_os = "linux")` tests below call this, so on every other
/// target it is dead code and the workspace's `-D warnings` clippy hook refuses
/// the build. The gate matches its callers'.
#[cfg(target_os = "linux")]
fn passed_data_auth(status: reqwest::StatusCode, body: &str) -> bool {
    let problem = serde_json::from_str::<Value>(body).ok();
    let problem_type = problem.as_ref().and_then(|json| json["type"].as_str());
    let detail = problem.as_ref().and_then(|json| json["detail"].as_str()).unwrap_or_default();
    status == reqwest::StatusCode::OK
        || (status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            && (problem_type == Some("https://docs.example.com/errors/history-unavailable")
                || (problem_type == Some("https://docs.example.com/errors/service-unavailable")
                    && detail.starts_with("the session index is still opening"))))
}

/// SDS5 (`specs/Sensitive-Data-Sources.md` § "Daemon authentication as
/// implemented"): against a real daemon, a plain loopback request to a data
/// endpoint is refused; `ah webui --login-url` yields a one-time link that is
/// exchanged for an `HttpOnly`, `SameSite=Strict` cookie that passes; `ah
/// webui --gui-token` yields a token that passes; and a process in a nested
/// user + PID namespace (the shape of every Linux sandbox) that asks the
/// control socket for a UI credential is refused, with no secret on the wire.
///
/// The history key is kept away from this host's real stores: the daemon
/// runs in this process, which injects its keys from a temporary directory
/// (`ah_local_db::TEST_INJECTED_KEYS_DIR_ENV`), and the session bus and
/// runtime directory are pointed at an empty temporary directory as well. The
/// response is `200` (injected key) or `503 history-unavailable`; both mean
/// the request passed authentication. No token or code is printed.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn webui_credentials_reach_data_endpoints_and_a_sandboxed_peer_gets_none() {
    let _env = env_snapshot::EnvSnapshot::take();
    use ah_core::control_plane_wire::{
        ControlRequest, ControlResponse, MintUiCredentialRequest, UI_CREDENTIAL_LOGIN_CODE,
    };

    let env = TestEnv::new();
    let isolated = tempfile::tempdir().expect("isolated key dir");
    let _keys = EnvVarGuard::set(
        ah_local_db::TEST_INJECTED_KEYS_DIR_ENV,
        &isolated.path().join("test-keys").to_string_lossy(),
    );
    let _bus = EnvVarGuard::remove("DBUS_SESSION_BUS_ADDRESS");
    let _runtime = EnvVarGuard::set("XDG_RUNTIME_DIR", &isolated.path().to_string_lossy());

    let spawn_args = env.serve_args_with_rest(60);
    let payload_version = ah_cli::daemon::payload_version_for_executable(
        &std::env::current_exe().expect("locate current test executable"),
    );
    let _payload = EnvVarGuard::set("AH_DAEMON_PAYLOAD_VERSION", &payload_version);
    let daemon = tokio::spawn(async move {
        let _ = spawn_args.run().await;
    });
    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("daemon should advertise REST endpoint");
    let rest = pid.rest.clone().expect("rest endpoint");
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while Instant::now() < deadline && !env.control_sock.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        env.control_sock.exists(),
        "control socket should have appeared"
    );
    let _pid_env = EnvVarGuard::set("AH_DAEMON_PID_FILE", &env.pid_file.to_string_lossy());
    let _sock_env = EnvVarGuard::set(
        "AH_DAEMON_CONTROL_SOCK",
        &env.control_sock.to_string_lossy(),
    );

    let base = format!("http://{}:{}", rest.host, rest.port);
    let status_url = format!("{base}/api/v1/chat-history/status");
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");

    // 1. A plain loopback caller is refused.
    let response = http.get(&status_url).send().await.expect("plain request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.contains("data-auth-required"), "{body}");

    // 2. `ah webui --login-url`: the link is exchanged once for the cookie.
    let mut out: Vec<u8> = Vec::new();
    run_thin(
        WebuiArgs {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            open: false,
            login_url: true,
            gui_token: false,
        },
        &mut out,
    )
    .await
    .expect("ah webui --login-url");
    let login_url = String::from_utf8(out).expect("utf-8").trim().to_string();
    assert!(
        login_url.starts_with(&format!("{base}/api/v1/auth/ui-login?code=")),
        "the printed URL is the daemon's login exchange (not shown: it holds a code)"
    );
    let login = http.get(&login_url).send().await.expect("login");
    assert_eq!(login.status(), reqwest::StatusCode::SEE_OTHER);
    let set_cookie = login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("the exchange sets a cookie")
        .to_string();
    let attributes: Vec<&str> = set_cookie.split(';').map(str::trim).collect();
    assert!(attributes.contains(&"HttpOnly") && attributes.contains(&"SameSite=Strict"));
    let response = http
        .get(&status_url)
        .header(reqwest::header::COOKIE, attributes[0])
        .send()
        .await
        .expect("cookie request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert!(passed_data_auth(status, &body), "cookie: {status} {body}");
    assert_eq!(
        http.get(&login_url).send().await.expect("reuse").status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "the login link works once"
    );

    // 3. `ah webui --gui-token`: the Electron GUI's token passes.
    let mut out: Vec<u8> = Vec::new();
    run_thin(
        WebuiArgs {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            open: false,
            login_url: false,
            gui_token: true,
        },
        &mut out,
    )
    .await
    .expect("ah webui --gui-token");
    let printed: Value = serde_json::from_slice(&out).expect("the GUI token is one JSON line");
    assert_eq!(printed["url"].as_str(), Some(format!("{base}/").as_str()));
    let token = printed["token"].as_str().expect("token").to_string();
    let response = http
        .get(&status_url)
        .header(reqwest::header::AUTHORIZATION, format!("AhUiToken {token}"))
        .send()
        .await
        .expect("GUI token request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert!(
        passed_data_auth(status, &body),
        "GUI token: {status} {body}"
    );

    // 4. A peer in a nested user + PID namespace asks the same control socket
    //    for a login code. The trailing frame is malformed on purpose: the
    //    daemon closes the connection after answering the first request, so
    //    the peer's capture ends.
    let mut opener = ControlRequest::MintUiCredential(MintUiCredentialRequest {
        request_id: 7,
        kind: UI_CREDENTIAL_LOGIN_CODE,
    })
    .to_length_prefixed_bytes();
    opener.extend_from_slice(&[1, 0, 0, 0, 0xFF]);
    let control_sock = env.control_sock.clone();
    let captured = tokio::task::spawn_blocking(move || {
        let mut peer = ah_ipc::peer::nested_namespace_peer::spawn(&control_sock, &opener)
            .expect("fork the nested-namespace peer");
        let captured = peer.read_until_closed().expect("read the peer's capture");
        let code = peer.wait().expect("wait for the peer");
        (captured, code)
    })
    .await
    .expect("join");
    let (captured, code) = captured;
    assert_eq!(code, 0, "the nested peer must have connected and written");
    let response = ControlResponse::read_from(&mut captured.as_slice())
        .await
        .expect("the daemon answered the nested peer");
    match response {
        ControlResponse::MintUiCredential(reply) => {
            assert_eq!(reply.request_id, 7);
            assert!(!reply.ok, "a sandboxed peer must get no UI credential");
            assert!(reply.secret.is_empty(), "no secret on the wire");
            let reason = String::from_utf8_lossy(&reply.error);
            assert!(reason.contains("sandboxed"), "{reason}");
        }
        other => panic!("unexpected reply to the nested peer: {other:?}"),
    }

    daemon.abort();
    let _ = daemon.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// The environment variable that turns [`webui_credential_mint_peer`] into
/// the sandboxed peer of
/// [`e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox`]: the
/// daemon's control socket to ask. Unset, the helper does nothing.
#[cfg(target_os = "linux")]
const MINT_PEER_SOCKET_ENV: &str = "AH_TEST_WEBUI_MINT_PEER_SOCKET";
/// The daemon's PID, whose `/proc` entry the peer reports on.
#[cfg(target_os = "linux")]
const MINT_PEER_DAEMON_PID_ENV: &str = "AH_TEST_WEBUI_MINT_PEER_DAEMON_PID";
/// The prefix of each line the peer reports.
#[cfg(target_os = "linux")]
const MINT_PEER_LINE: &str = "MINT-PEER ";

/// Not a test of its own: the peer that
/// [`e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox`] runs,
/// this test binary re-executed with [`MINT_PEER_SOCKET_ENV`] set, inside a
/// real `ah sandbox` and, as the control, outside it. It asks the daemon's
/// control socket for each kind of UI credential, one connection each, and
/// prints one JSON line per answer (whether it was granted and the secret's
/// length, never the secret), and whether the daemon's process is visible in
/// `/proc`. Without the variable it returns at once.
#[cfg(target_os = "linux")]
#[test]
fn webui_credential_mint_peer() {
    use ah_core::control_plane_wire::{
        ControlRequest, ControlResponse, MintUiCredentialRequest,
        UI_CREDENTIAL_CONNECTION_GUI_TOKEN, UI_CREDENTIAL_GUI_TOKEN, UI_CREDENTIAL_LOGIN_CODE,
    };
    let Some(socket) = std::env::var_os(MINT_PEER_SOCKET_ENV) else {
        return;
    };
    // The report is this process's output to the test that runs it, not a log
    // line, so it is written to stdout directly.
    let report = |line: &str| {
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}").expect("write the peer's report");
        out.flush().expect("flush the peer's report");
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    for (name, kind) in [
        ("gui_token", UI_CREDENTIAL_GUI_TOKEN),
        ("login_code", UI_CREDENTIAL_LOGIN_CODE),
        ("connection_gui_token", UI_CREDENTIAL_CONNECTION_GUI_TOKEN),
    ] {
        let answer = runtime.block_on(async {
            let mut stream = tokio::net::UnixStream::connect(&socket)
                .await
                .map_err(|error| format!("connect: {error}"))?;
            let request = ControlRequest::MintUiCredential(MintUiCredentialRequest {
                request_id: u64::from(kind),
                kind,
            });
            stream
                .write_all(&request.to_length_prefixed_bytes())
                .await
                .map_err(|error| format!("write: {error}"))?;
            match ControlResponse::read_from(&mut stream).await {
                Ok(ControlResponse::MintUiCredential(reply)) => Ok(serde_json::json!({
                    "kind": name,
                    "reached": true,
                    "ok": reply.ok,
                    "secret_len": reply.secret.len(),
                    "error": String::from_utf8_lossy(&reply.error),
                })),
                Ok(other) => Err(format!("unexpected reply: {other:?}")),
                Err(error) => Err(format!("read: {error}")),
            }
        });
        let line = answer.unwrap_or_else(
            |error| serde_json::json!({ "kind": name, "reached": false, "error": error }),
        );
        report(&format!("{MINT_PEER_LINE}{line}"));
    }
    if let Some(pid) = std::env::var_os(MINT_PEER_DAEMON_PID_ENV) {
        let proc_entry = std::path::Path::new("/proc").join(pid);
        let visible = proc_entry.join("mem").exists() || proc_entry.join("environ").exists();
        report(&format!(
            "{MINT_PEER_LINE}{}",
            serde_json::json!({ "kind": "daemon_proc", "visible": visible })
        ));
    }
}

/// The peer's report lines, by kind.
#[cfg(target_os = "linux")]
fn mint_peer_report(stdout: &str) -> std::collections::HashMap<String, Value> {
    stdout
        .lines()
        // libtest prints the test's name on the same line as its first output.
        .filter_map(|line| line.split_once(MINT_PEER_LINE).map(|(_, json)| json.trim()))
        .filter_map(|json| serde_json::from_str::<Value>(json).ok())
        .filter_map(|value| Some((value["kind"].as_str()?.to_string(), value)))
        .collect()
}

/// Every file under `dir` that holds `needle`.
#[cfg(target_os = "linux")]
fn files_containing(dir: &std::path::Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            found.extend(files_containing(&path, needle));
        } else if kind.is_file()
            && std::fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
        {
            found.push(path);
        }
    }
    found
}

/// Operator decision Q's condition, kept as a test
/// (`specs/Department-SaaS-Connectors.md` § Approval Proposals, "The WebUI
/// decides as the local owner"): a single-user server accepts a proposal
/// decision with the person's GUI token, so an agent in a sandbox must be
/// unable to obtain one. Against a real daemon, a peer run
/// inside a real `ah sandbox` (the launcher every sandboxed session and job
/// runs through) reaches the daemon's control socket and is refused every UI
/// credential: the GUI token, the WebUI login code that the session cookie is
/// exchanged for (so a sandbox cannot sign a WebUI in either), and the
/// connection-bound GUI token. It cannot see the
/// daemon's process either (`/proc/<pid>`), where the daemon keeps the
/// issued credentials, as digests only. The same peer run outside the sandbox
/// is granted a GUI token, so the refusal is the sandbox's and not a broken
/// peer; and that token is in no file the daemon wrote, so there is no file
/// for a sandbox to read.
///
/// The browser's copy of a signed-in WebUI's cookie is unreachable too (the
/// operator's decision of 2026-11-19: the Linux sandbox hides the browsers'
/// profile directories, `ah_domain_types::browser_stores`). A live
/// `ah_ui_session` cookie, obtained through the real one-time login exchange
/// and proven to authenticate a data endpoint, is planted, as a browser keeps
/// it, in a fixture home: Firefox's `cookies.sqlite`, Chromium's and Chrome's
/// `Default/Cookies`, and the Snap Firefox's and Flatpak Chrome's copies.
/// Inside a real `ah sandbox` run with that `HOME`, each read fails and the
/// cookie appears in no output, as `~/.ssh` (the control the decision names)
/// is hidden; Playwright's browser cache in the same home stays readable, so
/// the home is reachable and the denials are the masking's. The same reads
/// outside the sandbox return the cookie, so the fixture is real. The stores
/// are plain files holding the cookie's record rather than real browser
/// databases: the claim is what the sandbox lets a process read at those
/// paths, which a browser's own file format would not change, and the real
/// user's profiles are never read.
///
/// The control socket and the PID file live under the workspace `target/`
/// directory, not `/tmp`, because the sandbox's private `/tmp` would hide a
/// socket there and make the refusal vacuous: the peer reports that it
/// reached the daemon. Skipped, with the reason, where the local sandbox
/// cannot start (no unprivileged user namespaces or delegated cgroup).
///
/// The body runs on the entrypoint stack, and the runtime's workers (which
/// run the in-process daemon) get the same stack. That deviates from `ah`'s
/// own runtime, whose workers keep tokio's default 2 MiB: in a debug build
/// the daemon's startup overflows such a worker, an open defect
/// (`issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org`;
/// the SDS5 test above aborts on it,
/// `issues/2026-11-18-the-sds5-webui-credentials-daemon-rest-test-overflows-a-tokio-worker-stack.org`).
/// This test's claim is what a sandbox can reach, not the stack, so it does
/// not wait on that fix; the stack is no part of the property it proves.
#[cfg(target_os = "linux")]
#[test]
#[serial_test::serial(env)]
fn e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox() {
    ah_cli::on_ah_main_stack(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .enable_all()
            .build()
            .expect("build the test's tokio runtime")
            .block_on(webui_decision_credentials_are_not_reachable_from_a_sandbox())
    });
}

#[cfg(target_os = "linux")]
async fn webui_decision_credentials_are_not_reachable_from_a_sandbox() {
    let _env = env_snapshot::EnvSnapshot::take();
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let scratch = tempfile::tempdir().expect("scratch directory");
    let probe = Command::new(&ah)
        .args(["sandbox", "--", "true"])
        .current_dir(scratch.path())
        .env("AH_CACHE_HOME", scratch.path().join("cache"))
        .env("XDG_CACHE_HOME", scratch.path().join("cache"))
        .reliable_output()
        .expect("run `ah sandbox`");
    if !probe.status.success() {
        let reason = format!(
            "the local sandbox cannot start on this host ({}). Runs on a Linux host with \
             unprivileged user namespaces and a delegated cgroup.",
            String::from_utf8_lossy(&probe.stderr).lines().last().unwrap_or_default()
        );
        ci_skip_tracker::skip_void!(reason.as_str());
    }

    // `ah sandbox` creates its scope over the user's systemd bus, so it is run
    // with the session's own runtime directory and bus, which the in-process
    // daemon below does not get.
    let session_runtime = std::env::var_os("XDG_RUNTIME_DIR");
    let session_bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
    let sandbox_session_env = [
        ("XDG_RUNTIME_DIR", session_runtime.clone()),
        ("DBUS_SESSION_BUS_ADDRESS", session_bus.clone()),
    ];
    let env = TestEnv::new();
    let isolated = tempfile::tempdir().expect("isolated key dir");
    let _keys = EnvVarGuard::set(
        ah_local_db::TEST_INJECTED_KEYS_DIR_ENV,
        &isolated.path().join("test-keys").to_string_lossy(),
    );
    let _bus = EnvVarGuard::remove("DBUS_SESSION_BUS_ADDRESS");
    let _runtime = EnvVarGuard::set("XDG_RUNTIME_DIR", &isolated.path().to_string_lossy());
    // A short directory under `target/` (a Unix socket path is limited to 108
    // bytes), visible inside the sandbox.
    let visible_base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/q-sbx");
    std::fs::create_dir_all(&visible_base).expect("fixture base");
    let visible = tempfile::Builder::new()
        .prefix("d")
        .tempdir_in(&visible_base)
        .expect("visible daemon directory");
    let visible_dir = visible.path().canonicalize().expect("canonical fixture");
    let control_sock = visible_dir.join("c.sock");
    let pid_file = visible_dir.join("daemon.pid");
    let mut spawn_args = env.serve_args_with_rest(60);
    spawn_args.control_sock = Some(control_sock.clone());
    spawn_args.pid_file = Some(pid_file.clone());
    let payload_version = ah_cli::daemon::payload_version_for_executable(
        &std::env::current_exe().expect("locate current test executable"),
    );
    let _payload = EnvVarGuard::set("AH_DAEMON_PAYLOAD_VERSION", &payload_version);
    let daemon = tokio::spawn(async move {
        let _ = spawn_args.run().await;
    });
    let pid = wait_for_pid_file_with_rest(&pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("daemon should advertise REST endpoint");
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while Instant::now() < deadline && !control_sock.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(control_sock.exists(), "control socket should have appeared");
    let _pid_env = EnvVarGuard::set("AH_DAEMON_PID_FILE", &pid_file.to_string_lossy());
    let _sock_env = EnvVarGuard::set("AH_DAEMON_CONTROL_SOCK", &control_sock.to_string_lossy());

    let peer_exe = std::env::current_exe().expect("this test binary");
    let peer_args = format!(
        "export {MINT_PEER_SOCKET_ENV}='{}' {MINT_PEER_DAEMON_PID_ENV}='{}'; exec '{}' --exact \
         webui_credential_mint_peer --nocapture --test-threads 1",
        control_sock.display(),
        pid.pid,
        peer_exe.display()
    );

    // The control: the same peer, unsandboxed, is granted a GUI token.
    let control = tokio::task::spawn_blocking({
        let peer_args = peer_args.clone();
        move || Command::new("sh").args(["-c", &peer_args]).reliable_output()
    })
    .await
    .expect("join")
    .expect("run the unsandboxed peer");
    let control_out = String::from_utf8_lossy(&control.stdout).to_string();
    let control_report = mint_peer_report(&control_out);
    assert_eq!(
        control_report.get("gui_token").unwrap_or(&Value::Null)["ok"],
        Value::Bool(true),
        "the unsandboxed peer is granted a GUI token: {control_out}"
    );
    assert_eq!(
        control_report.get("daemon_proc").unwrap_or(&Value::Null)["visible"],
        Value::Bool(true),
        "outside the sandbox the daemon's process is visible: {control_out}"
    );

    // A GUI token is in no file: mint one here and look for it in every file
    // of the daemon's state (its database included) and of this fixture.
    let mut minted: Vec<u8> = Vec::new();
    run_thin(
        WebuiArgs {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            open: false,
            login_url: false,
            gui_token: true,
        },
        &mut minted,
    )
    .await
    .expect("ah webui --gui-token");
    let printed: Value = serde_json::from_slice(&minted).expect("one JSON line");
    let token = printed["token"].as_str().expect("token").to_string();
    let db_path = PathBuf::from(std::env::var_os("AH_DAEMON_DB_PATH").expect("the daemon db"));
    let mut on_disk = files_containing(&visible_dir, token.as_bytes());
    if std::fs::read(&db_path)
        .is_ok_and(|bytes| bytes.windows(token.len()).any(|window| window == token.as_bytes()))
    {
        on_disk.push(db_path.clone());
    }
    assert!(on_disk.is_empty(), "a GUI token was written to {on_disk:?}");

    // The peer inside a real sandbox.
    let sandboxed = tokio::task::spawn_blocking({
        let ah = ah.clone();
        let scratch = scratch.path().to_path_buf();
        let control_sock = control_sock.clone();
        move || {
            let mut command = Command::new(&ah);
            command
                .args(["sandbox", "--", "sh", "-c", &peer_args])
                .current_dir(&scratch)
                .env("AH_CACHE_HOME", scratch.join("cache"))
                .env("XDG_CACHE_HOME", scratch.join("cache"))
                .env("AH_DAEMON_CONTROL_SOCK", &control_sock);
            for (name, value) in [
                ("XDG_RUNTIME_DIR", session_runtime),
                ("DBUS_SESSION_BUS_ADDRESS", session_bus),
            ] {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
            command.reliable_output()
        }
    })
    .await
    .expect("join")
    .expect("run the sandboxed peer");
    let out = String::from_utf8_lossy(&sandboxed.stdout).to_string();
    let err = String::from_utf8_lossy(&sandboxed.stderr).to_string();
    let report = mint_peer_report(&out);
    for kind in ["gui_token", "login_code", "connection_gui_token"] {
        let answer = report
            .get(kind)
            .unwrap_or_else(|| panic!("the sandboxed peer did not report {kind}: {out}\n{err}"));
        assert_eq!(
            answer["reached"],
            Value::Bool(true),
            "the sandboxed peer must reach the daemon, or the refusal proves nothing: {answer}"
        );
        assert_eq!(
            answer["ok"],
            Value::Bool(false),
            "a sandboxed peer must get no {kind}: {answer}"
        );
        assert_eq!(
            answer["secret_len"],
            Value::from(0),
            "no secret on the wire: {answer}"
        );
        assert!(
            answer["error"].as_str().unwrap_or_default().contains("sandboxed"),
            "refused because it is sandboxed: {answer}"
        );
    }
    assert_eq!(
        report.get("daemon_proc").unwrap_or(&Value::Null)["visible"],
        Value::Bool(false),
        "the daemon's process (its memory holds the credential digests) is hidden: {out}"
    );

    // The browser's copy of a live WebUI session cookie. Sign a WebUI in as
    // `ah webui --open` does, and prove the cookie authenticates.
    let rest = pid.rest.clone().expect("rest endpoint");
    let base = format!("http://{}:{}", rest.host, rest.port);
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let mut printed_login: Vec<u8> = Vec::new();
    run_thin(
        WebuiArgs {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            open: false,
            login_url: true,
            gui_token: false,
        },
        &mut printed_login,
    )
    .await
    .expect("ah webui --login-url");
    let login_url = String::from_utf8(printed_login).expect("utf-8").trim().to_string();
    let login = http.get(&login_url).send().await.expect("login exchange");
    assert_eq!(login.status(), reqwest::StatusCode::SEE_OTHER);
    let cookie = login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("the exchange sets the session cookie")
        .trim()
        .to_string();
    let cookie_value = cookie
        .strip_prefix("ah_ui_session=")
        .expect("the WebUI session cookie")
        .to_string();
    let response = http
        .get(format!("{base}/api/v1/chat-history/status"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .expect("cookie request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert!(
        passed_data_auth(status, &body),
        "the planted cookie is a live session: {status} {body}"
    );

    // A fixture home under `target/` (a `/tmp` home would be hidden by the
    // sandbox's private `/tmp` and prove nothing), holding the cookie where
    // each browser keeps it (as a Netscape cookie-file record), an SSH key and
    // Playwright's browser cache.
    let jar = tempfile::Builder::new()
        .prefix("h")
        .tempdir_in(&visible_base)
        .expect("fixture home");
    let jar_home = jar.path().canonicalize().expect("canonical fixture home");
    let browser_record = format!("127.0.0.1\tFALSE\t/\tFALSE\t0\tah_ui_session\t{cookie_value}\n");
    let stores = [
        ".mozilla/firefox/abc.default-release/cookies.sqlite",
        ".config/chromium/Default/Cookies",
        ".config/google-chrome/Default/Cookies",
        "snap/firefox/common/.mozilla/firefox/x.default/cookies.sqlite",
        ".var/app/com.google.Chrome/config/google-chrome/Default/Cookies",
    ];
    let ssh_key = ".ssh/id_test";
    let playwright = ".cache/ms-playwright/chromium-1/INSTALLATION_COMPLETE";
    let every_file: Vec<&str> = stores.iter().copied().chain([ssh_key, playwright]).collect();
    for relative in &every_file {
        let content = match *relative {
            relative if relative == ssh_key => "FIXTURE-SSH-KEY\n",
            relative if relative == playwright => "VISIBLE\n",
            _ => browser_record.as_str(),
        };
        let path = jar_home.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture directory");
        std::fs::write(&path, content).expect("fixture file");
    }
    // One line per file: `JAR READ <path> <content>` or `JAR DENIED <path>`.
    let mut read_script = String::new();
    for relative in &every_file {
        read_script.push_str(&format!(
            "if c=$(cat '{p}' 2>/dev/null) && [ -n \"$c\" ]; then echo \"JAR READ {p} $c\"; \
             else echo \"JAR DENIED {p}\"; fi\n",
            p = jar_home.join(relative).display()
        ));
    }
    let jar_report = |stdout: &str| -> std::collections::HashMap<String, bool> {
        stdout
            .lines()
            .filter_map(|line| line.split_once("JAR ").map(|(_, rest)| rest))
            .filter_map(|rest| {
                let (verdict, rest) = rest.split_once(' ')?;
                let path = rest.split_whitespace().next()?;
                Some((path.to_string(), verdict == "READ"))
            })
            .collect()
    };
    let jar_env = [
        ("HOME", jar_home.clone()),
        ("XDG_CONFIG_HOME", jar_home.join(".config")),
        ("XDG_DATA_HOME", jar_home.join(".local/share")),
    ];

    // Outside the sandbox every file reads, the cookie included: the fixture
    // is real.
    let outside = tokio::task::spawn_blocking({
        let read_script = read_script.clone();
        let jar_env = jar_env.clone();
        move || Command::new("sh").args(["-c", &read_script]).envs(jar_env).reliable_output()
    })
    .await
    .expect("join")
    .expect("read the fixture outside the sandbox");
    let outside_out = String::from_utf8_lossy(&outside.stdout).to_string();
    let outside_report = jar_report(&outside_out);
    for relative in &every_file {
        let path = jar_home.join(relative).display().to_string();
        assert_eq!(
            outside_report.get(&path),
            Some(&true),
            "outside the sandbox {path} reads: {outside_out}"
        );
    }
    assert_eq!(
        outside_out.matches(cookie_value.as_str()).count(),
        stores.len(),
        "outside the sandbox each browser store holds the live cookie: {outside_out}"
    );

    // Inside a real `ah sandbox` with that home: every browser store and the
    // SSH key are hidden and the cookie appears nowhere, while Playwright's
    // cache in the same home still reads.
    let inside = tokio::task::spawn_blocking({
        let ah = ah.clone();
        let scratch = scratch.path().to_path_buf();
        move || {
            let mut command = Command::new(&ah);
            command
                .args(["sandbox", "--", "sh", "-c", &read_script])
                .current_dir(&scratch)
                .env("AH_CACHE_HOME", scratch.join("cache"))
                .env("XDG_CACHE_HOME", scratch.join("cache"))
                .envs(jar_env);
            for (name, value) in sandbox_session_env {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
            command.reliable_output()
        }
    })
    .await
    .expect("join")
    .expect("read the fixture inside the sandbox");
    let inside_out = String::from_utf8_lossy(&inside.stdout).to_string();
    let inside_err = String::from_utf8_lossy(&inside.stderr).to_string();
    let inside_report = jar_report(&inside_out);
    assert_eq!(
        inside_report.get(&jar_home.join(playwright).display().to_string()),
        Some(&true),
        "the fixture home is reachable inside the sandbox (Playwright's cache reads), or the \
         denials prove nothing: {inside_out}\n{inside_err}"
    );
    for relative in stores.iter().copied().chain([ssh_key]) {
        let path = jar_home.join(relative).display().to_string();
        assert_eq!(
            inside_report.get(&path),
            Some(&false),
            "inside the sandbox {path} must not read: {inside_out}\n{inside_err}"
        );
    }
    assert!(
        !inside_out.contains(cookie_value.as_str()) && !inside_err.contains(cookie_value.as_str()),
        "the live WebUI cookie must not reach the sandbox: {inside_out}\n{inside_err}"
    );

    daemon.abort();
    let _ = daemon.await;
}

/// SDS6 (`specs/Sensitive-Data-Sources.md` § "Step-up, budgets, masking and
/// audit as implemented (SDS6)"): against a real daemon, `ah chat-history
/// passphrase set` sets the first history passphrase (no OS presence on
/// Linux, so the first factor needs no prior step-up), replacing it steps up
/// with the current one first, and `ah audit data-sources` shows both changes
/// and the step-up in a verified chain. The factor file sits beside the daemon
/// database, owner-only, and holds no passphrase. Every passphrase is an
/// invented fixture.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn cli_passphrase_and_audit_commands_drive_the_daemons_step_up() {
    let _env = env_snapshot::EnvSnapshot::take();
    use ah_cli::data_access_cmd::{
        AuditDataSourcesArgs, PassphraseArgs, PassphraseCommands, PassphraseSetArgs,
        run_audit_data_sources,
    };

    let env = TestEnv::new();
    // The daemon keeps its step-up factors beside its database: give this
    // test's database a directory of its own.
    let db_dir = tempfile::tempdir().expect("db dir");
    let db_path = db_dir.path().join("daemon.sqlite");
    std::fs::copy(seeded_daemon_db(), &db_path).expect("copy seeded daemon db");
    let _db = EnvVarGuard::set("AH_DAEMON_DB_PATH", &db_path.to_string_lossy());
    let _bus = EnvVarGuard::remove("DBUS_SESSION_BUS_ADDRESS");

    let spawn_args = env.serve_args_with_rest(60);
    let payload_version = ah_cli::daemon::payload_version_for_executable(
        &std::env::current_exe().expect("locate current test executable"),
    );
    let _payload = EnvVarGuard::set("AH_DAEMON_PAYLOAD_VERSION", &payload_version);
    let daemon = tokio::spawn(async move {
        let _ = spawn_args.run().await;
    });
    wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("daemon should advertise REST endpoint");
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while Instant::now() < deadline && !env.control_sock.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _pid_env = EnvVarGuard::set("AH_DAEMON_PID_FILE", &env.pid_file.to_string_lossy());
    let _sock_env = EnvVarGuard::set(
        "AH_DAEMON_CONTROL_SOCK",
        &env.control_sock.to_string_lossy(),
    );

    let secrets = tempfile::tempdir().expect("passphrase dir");
    let first = secrets.path().join("first");
    let second = secrets.path().join("second");
    std::fs::write(&first, "invented-first-passphrase\n").expect("write");
    std::fs::write(&second, "invented-second-passphrase\n").expect("write");

    PassphraseArgs {
        command: PassphraseCommands::Set(PassphraseSetArgs {
            passphrase_file: Some(first.clone()),
            current_passphrase_file: None,
        }),
    }
    .run(false)
    .await
    .expect("ah chat-history passphrase set (first factor)");

    // Replacing it needs a step-up; without the current passphrase it fails.
    let refused = PassphraseArgs {
        command: PassphraseCommands::Set(PassphraseSetArgs {
            passphrase_file: Some(second.clone()),
            current_passphrase_file: Some(second.clone()),
        }),
    }
    .run(false)
    .await
    .expect_err("a wrong current passphrase is refused");
    assert!(format!("{refused:#}").contains("step-up"), "{refused:#}");
    PassphraseArgs {
        command: PassphraseCommands::Set(PassphraseSetArgs {
            passphrase_file: Some(second.clone()),
            current_passphrase_file: Some(first.clone()),
        }),
    }
    .run(false)
    .await
    .expect("ah chat-history passphrase set (replace, after a step-up)");

    let factors = db_dir.path().join("step-up-factors.json");
    let text = std::fs::read_to_string(&factors).expect("the factor file beside the database");
    assert!(!text.contains("invented-"), "only the verifier is stored");
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&factors).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let mut out: Vec<u8> = Vec::new();
    run_audit_data_sources(
        AuditDataSourcesArgs {
            limit: 100,
            since: None,
            verify: true,
            json: true,
        },
        &mut out,
    )
    .await
    .expect("ah audit data-sources --json --verify");
    let listing: Value = serde_json::from_slice(&out).expect("JSON");
    assert_eq!(listing["chain"]["verified"], true);
    let records = listing["records"].as_array().expect("records");
    let reasons: Vec<(&str, &str, &str)> = records
        .iter()
        .map(|record| {
            (
                record["verb"].as_str().unwrap_or_default(),
                record["decision"].as_str().unwrap_or_default(),
                record["reason"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        reasons,
        vec![
            ("data-source.step-up-factor", "allow", "passphrase-replaced"),
            ("data-source.step-up", "allow", "granted"),
            ("data-source.step-up", "deny", "verification-failed"),
            ("data-source.step-up-factor", "allow", "passphrase-set"),
        ],
        "newest first"
    );
    assert_eq!(records[0]["detail"]["basis"], "step-up-grant");
    assert_eq!(records[3]["detail"]["basis"], "first-factor");
    assert!(!String::from_utf8_lossy(&out).contains("invented-"));

    daemon.abort();
    let _ = daemon.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// Account Limits Dashboard AL3 (`specs/Account-Limits-Dashboard.md`
/// § REST API): a real daemon lists the accounts of the credential registry
/// its own configuration names (`run_unified_server` sets
/// `ServerConfig::credential_registry` from it), before any limit was
/// observed, behind the SDS5 data-endpoint guard, and never with a stored
/// credential. AL6: it also derives each account's credential expiry facts
/// under this host's device id (`ServerConfig::account_limits_device_id`).
///
/// `AH_HOME` points the configuration and the registry at a temporary
/// directory holding two invented accounts, each with a marker "secret" in
/// its credential file. No mock: the real daemon, the real registry files and
/// the GUI token from `ah webui --gui-token`, which is not printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn daemon_lists_its_credential_registry_on_the_account_limits_endpoint() {
    let _env = env_snapshot::EnvSnapshot::take();
    const MARKER: &str = "AL3DAEMONMARKER";

    let env = TestEnv::new();
    let ah_home = tempfile::tempdir().expect("AH_HOME");
    let _ah_home = EnvVarGuard::set("AH_HOME", &ah_home.path().to_string_lossy());
    let credentials = ah_credentials::CredentialsConfig::default();
    let mut registry = ah_credentials::types::AccountRegistry::new();
    for (name, agent, data) in [
        (
            "al3-daemon-work",
            ah_credentials::AgentSoftware::Claude,
            serde_json::json!({ "claudeAiOauth": {
                "accessToken": format!("sk-ant-oat01-{MARKER}-work"),
                "expiresAt": 4_102_444_800_000_u64
            }}),
        ),
        (
            "al3-daemon-key",
            ah_credentials::AgentSoftware::Codex,
            serde_json::json!({ "OPENAI_API_KEY": format!("sk-{MARKER}-key") }),
        ),
    ] {
        let account = ah_credentials::Account::new(name.to_string(), agent);
        registry.add_account(account.clone());
        ah_credentials::storage::write_account_credentials(
            &credentials,
            &account,
            &data,
            None,
            None,
        )
        .await
        .expect("write the fixture account");
    }
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");

    let spawn_args = env.serve_args_with_rest(60);
    let payload_version = ah_cli::daemon::payload_version_for_executable(
        &std::env::current_exe().expect("locate current test executable"),
    );
    let _payload = EnvVarGuard::set("AH_DAEMON_PAYLOAD_VERSION", &payload_version);
    let daemon = tokio::spawn(async move {
        let _ = spawn_args.run().await;
    });
    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("daemon should advertise REST endpoint");
    let rest = pid.rest.clone().expect("rest endpoint");
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while Instant::now() < deadline && !env.control_sock.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        env.control_sock.exists(),
        "control socket should have appeared"
    );
    let _pid_env = EnvVarGuard::set("AH_DAEMON_PID_FILE", &env.pid_file.to_string_lossy());
    let _sock_env = EnvVarGuard::set(
        "AH_DAEMON_CONTROL_SOCK",
        &env.control_sock.to_string_lossy(),
    );

    let url = format!("http://{}:{}/api/v1/account-limits", rest.host, rest.port);
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");

    // The tenant-zero fallback of other routes does not reach this one.
    let response = http.get(&url).send().await.expect("plain request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.contains("data-auth-required"), "{body}");

    let mut out: Vec<u8> = Vec::new();
    run_thin(
        WebuiArgs {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            open: false,
            login_url: false,
            gui_token: true,
        },
        &mut out,
    )
    .await
    .expect("ah webui --gui-token");
    let printed: Value = serde_json::from_slice(&out).expect("the GUI token is one JSON line");
    let token = printed["token"].as_str().expect("token").to_string();
    let authorization = format!("AhUiToken {token}");

    let response = http
        .get(&url)
        .header(reqwest::header::AUTHORIZATION, &authorization)
        .send()
        .await
        .expect("list request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    assert!(
        !body.contains(MARKER),
        "a stored credential reached the list"
    );
    let list: Value = serde_json::from_str(&body).expect("JSON list");
    let accounts = list["accounts"].as_array().expect("accounts");
    let ids: Vec<&str> =
        accounts.iter().filter_map(|account| account["account_id"].as_str()).collect();
    assert!(ids.contains(&"claude:al3-daemon-work"), "{ids:?}");
    assert!(ids.contains(&"codex:al3-daemon-key"), "{ids:?}");
    let work = accounts
        .iter()
        .find(|account| account["account_id"] == "claude:al3-daemon-work")
        .expect("the work account");
    assert_eq!(work["windows"], serde_json::json!([]));
    assert_eq!(work["availability"]["state"], "unknown");
    assert_eq!(work["limit_provider"], "anthropic");

    let response = http
        .get(format!("{url}/claude%3Aal3-daemon-work"))
        .header(reqwest::header::AUTHORIZATION, &authorization)
        .send()
        .await
        .expect("account request");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.expect("body");
    assert!(
        !body.contains(MARKER),
        "a stored credential reached the account"
    );

    // AL6: `run_unified_server` also sets `account_limits_device_id`, so the
    // daemon derives the registry's credential facts on this host's device.
    let deadline = Instant::now() + Duration::from_secs(15);
    let derived = loop {
        let response = http
            .get(format!("{url}/claude%3Aal3-daemon-work"))
            .header(reqwest::header::AUTHORIZATION, &authorization)
            .send()
            .await
            .expect("account request");
        let body = response.text().await.expect("body");
        assert!(
            !body.contains(MARKER),
            "a stored credential reached the account's facts"
        );
        let account: Value = serde_json::from_str(&body).expect("JSON account");
        let derived = account["credentials"].as_array().and_then(|credentials| {
            credentials
                .iter()
                .find(|facts| facts["source"] == "credential_metadata")
                .cloned()
        });
        if let Some(derived) = derived {
            break derived;
        }
        assert!(
            Instant::now() < deadline,
            "the daemon derives its registry's credential facts: {body}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(derived["access_expires_at_ms"], 4_102_444_800_000_i64);
    let device_id = derived["device_id"].as_str().expect("device id");
    assert!(
        device_id.len() == 32 && device_id.chars().all(|c| c.is_ascii_hexdigit()),
        "the facts carry this host's device id"
    );

    daemon.abort();
    let _ = daemon.await;
    let _ = std::fs::remove_file(&env.pid_file);
    let _ = std::fs::remove_file(&env.control_sock);
    let _ = std::fs::remove_file(&env.webui_pid_file);
}

/// FBAL-M4 (`specs/CLI/fleet.md` § `ah fleet balance`; plan test
/// `e2e_ah_fleet_balance_prints_the_snapshot`): `ah fleet balance`, with no
/// `--server`, asks this machine's daemon, and its table names the same
/// binding resource per pool as the daemon's REST snapshot. It does so with a
/// hub and a hub credential in its environment (`AH_REMOTE_SERVER` naming a
/// port nothing listens on, `AH_API_KEY`), as a hub user keeps them for
/// their other commands: they must not turn the default away from the daemon
/// (the verifier's B1). `AH_API_BASE_URL` would (choice of 2026-12-16), so
/// the command runs without it.
///
/// No hub and no mock: the real unified daemon of an isolated `AH_HOME`
/// computes the balance (an empty fleet); the `ah` binary mints its GUI token
/// over the daemon's control socket, as the command does for a human. The
/// snapshot is read just before and just after the command, and the table's
/// state must match one of them, since a sample may land between the reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn e2e_ah_fleet_balance_prints_the_snapshot() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();
    let ah_home = tempfile::tempdir().expect("AH_HOME");
    let _ah_home = EnvVarGuard::set("AH_HOME", &ah_home.path().to_string_lossy());
    let spawn_args = env.serve_args_with_rest(60);
    let payload_version = ah_cli::daemon::payload_version_for_executable(
        &std::env::current_exe().expect("locate current test executable"),
    );
    let _payload = EnvVarGuard::set("AH_DAEMON_PAYLOAD_VERSION", &payload_version);
    let daemon = tokio::spawn(async move {
        let _ = spawn_args.run().await;
    });
    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("daemon should advertise REST endpoint");
    let rest = pid.rest.clone().expect("rest endpoint");
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while Instant::now() < deadline && !env.control_sock.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        env.control_sock.exists(),
        "control socket should have appeared"
    );
    let _pid_env = EnvVarGuard::set("AH_DAEMON_PID_FILE", &env.pid_file.to_string_lossy());
    let _sock_env = EnvVarGuard::set(
        "AH_DAEMON_CONTROL_SOCK",
        &env.control_sock.to_string_lossy(),
    );

    // The REST snapshot, with a GUI token as the WebUI has.
    let mut out: Vec<u8> = Vec::new();
    run_thin(
        WebuiArgs {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: None,
            open: false,
            login_url: false,
            gui_token: true,
        },
        &mut out,
    )
    .await
    .expect("ah webui --gui-token");
    let printed: Value = serde_json::from_slice(&out).expect("the GUI token is one JSON line");
    let authorization = format!("AhUiToken {}", printed["token"].as_str().expect("token"));
    let url = format!("http://{}:{}/api/v1/fleet/balance", rest.host, rest.port);
    let http = reqwest::Client::new();
    let states = |snapshot: &Value| -> Vec<(String, String)> {
        snapshot["pools"]
            .as_array()
            .expect("pools")
            .iter()
            .map(|pool| {
                (
                    pool["pool"].as_str().expect("pool").to_string(),
                    pool["state"].as_str().expect("state").to_string(),
                )
            })
            .collect()
    };
    let before = states(&fleet_balance_snapshot(&http, &url, &authorization).await);

    let output = tokio::task::spawn_blocking({
        let ah_home = ah_home.path().to_path_buf();
        let pid_file = env.pid_file.clone();
        let control_sock = env.control_sock.clone();
        move || {
            session_command(&ah_home, &pid_file, &["fleet", "balance"])
                .env("AH_DAEMON_CONTROL_SOCK", control_sock)
                .env("AH_REMOTE_SERVER", "http://127.0.0.1:9")
                .env("AH_API_KEY", "ambient-hub-key")
                .env_remove("AH_API_BASE_URL")
                .reliable_output()
                .expect("run ah fleet balance")
        }
    })
    .await
    .expect("join");
    let after = states(&fleet_balance_snapshot(&http, &url, &authorization).await);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "ah fleet balance failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut lines = stdout.lines();
    let header: Vec<&str> = lines.next().expect("a header").split_whitespace().collect();
    assert_eq!(header[0], "POOL", "{stdout}");
    let state_column = header.iter().position(|h| *h == "STATE").expect("a STATE column");
    let printed: Vec<(String, String)> = lines
        .take_while(|line| !line.trim().is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split_whitespace().collect();
            (cells[0].to_string(), cells[state_column].to_string())
        })
        .collect();
    assert!(
        printed == before || printed == after,
        "the CLI's pools and states {printed:?} match the REST snapshot's {before:?} or {after:?}"
    );
    assert!(!printed.is_empty(), "the pool any is always present");

    // The daemon runs in this process (as in the AL3 test above): abort its
    // task rather than signal the pid in its PID file, which is this test's.
    daemon.abort();
}

/// The daemon's balance snapshot, once it computed one.
async fn fleet_balance_snapshot(http: &reqwest::Client, url: &str, authorization: &str) -> Value {
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    loop {
        let response = http
            .get(url)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .send()
            .await
            .expect("snapshot request");
        if response.status() == reqwest::StatusCode::OK {
            return response.json::<Value>().await.expect("snapshot JSON");
        }
        assert!(
            Instant::now() < deadline,
            "the daemon computed no snapshot: {}",
            response.status()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// FBAL-M4 (`specs/CLI/fleet.md` § `ah fleet balance`, exit statuses of
/// 2026-12-13 and 2026-12-14; the verifier's N1 and N7): the `ah` binary ends
/// with the status the command chose and says why on stderr, with nothing on
/// stdout. A usage error is 2 (`--watch`; a credential flag without
/// a server), a server that does not compute the balance 3 (named by
/// `--server`, by `--api-base-url` or by `AH_API_BASE_URL`, which name a
/// server as `--server` does: choice of 2026-12-16), a server that cannot be
/// reached 4, and a refusal 5.
///
/// No daemon: none of these reaches one. The server is a stub: the statuses
/// under test are the server's own answers (`501`, `401`), which no real
/// server of this test can be made to give on demand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ah_fleet_balance_exit_statuses() {
    let not_computed = fleet_balance_stub(StatusCode::NOT_IMPLEMENTED, "no balance here").await;
    let refusing = fleet_balance_stub(StatusCode::UNAUTHORIZED, "who are you").await;
    // A port nothing listens on: bound, then released.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("address");

    let home = tempfile::tempdir().expect("AH_HOME");
    let pid_file = home.path().join("server.pid");
    // Each case: the flags, `AH_API_BASE_URL` (removed when `None`), the
    // status and what stderr says.
    let cases: Vec<(Vec<String>, Option<String>, i32, &str)> = vec![
        (vec!["--watch".into()], None, 2, "--watch"),
        (vec!["--api-key".into(), "key".into()], None, 2, "--server"),
        (
            vec!["--server".into(), format!("http://{not_computed}/")],
            None,
            3,
            "no balance here",
        ),
        (
            vec!["--api-base-url".into(), format!("http://{not_computed}/")],
            None,
            3,
            "no balance here",
        ),
        (
            Vec::new(),
            Some(format!("http://{not_computed}/")),
            3,
            "no balance here",
        ),
        (
            vec!["--server".into(), format!("http://{closed}/")],
            None,
            4,
            "cannot be reached",
        ),
        (
            vec!["--server".into(), format!("http://{refusing}/")],
            None,
            5,
            "who are you",
        ),
    ];
    for (flags, api_base_url, code, says) in cases {
        let output = tokio::task::spawn_blocking({
            let home = home.path().to_path_buf();
            let pid_file = pid_file.clone();
            let flags = flags.clone();
            move || {
                let mut args = vec!["fleet", "balance"];
                args.extend(flags.iter().map(String::as_str));
                let mut command = session_command(&home, &pid_file, &args);
                match api_base_url {
                    Some(url) => command.env("AH_API_BASE_URL", url),
                    None => command.env_remove("AH_API_BASE_URL"),
                };
                command.reliable_output().expect("run ah fleet balance")
            }
        })
        .await
        .expect("join");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{flags:?}: {stderr}");
        assert!(
            output.stdout.is_empty(),
            "{flags:?}: stdout {:?}",
            output.stdout
        );
        assert!(
            stderr.contains("Error: ") && stderr.contains(says),
            "{flags:?}: {stderr}"
        );
    }
}

/// A server whose `GET /api/v1/fleet/balance` always answers `status` with a
/// problem document whose `detail` is `detail`; its address.
async fn fleet_balance_stub(status: StatusCode, detail: &'static str) -> std::net::SocketAddr {
    let app = Router::new().route(
        "/api/v1/fleet/balance",
        get(move || async move { (status, Json(serde_json::json!({ "detail": detail }))) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the stub");
    let addr = listener.local_addr().expect("the stub's address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}
