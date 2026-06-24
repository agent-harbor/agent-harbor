// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC2 smoke test: `ah server start` hosts both the REST listener and
//! the fleet QUIC service in one process, sharing an in-process SVID
//! CA.
//!
//! The test is intentionally minimal: it spawns the `ah` binary with
//! `--rest-port 0 --fleet-listen 127.0.0.1:0` plus a no-op ACP agent
//! command, polls the published PID file until the REST endpoint is
//! advertised, and verifies that:
//!
//! 1. The REST `/api/v1/healthz` endpoint responds with 200 (proves the
//!    REST listener bound and the AppState came up under the unified
//!    runtime).
//! 2. The advertised TCP port is reachable (proves the fleet QUIC
//!    listener does not steal the REST port, i.e. both services live in
//!    the same process and do not collide).
//!
//! We do NOT exercise the QUIC enrollment / executor handshake here —
//! the existing `fleet_e2e_test.rs` already drives the full executor
//! lifecycle. This test guards the SC2 invariant: a single
//! `ah server start` invocation brings up both endpoints.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use anyhow::{Context, Result, bail};

/// Generous readiness budget. The daemon's first start opens the
/// SQLite DB + runs migrations + binds sockets; under parallel test
/// load this routinely takes tens of seconds (see daemon_rest.rs for
/// the same rationale).
const READY_TIMEOUT: Duration = Duration::from_secs(120);

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

async fn wait_for_pid_file_with_rest_and_fleet(
    path: &std::path::Path,
    timeout: Duration,
) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() && parsed.fleet.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

async fn wait_for_health_ok(host: &str, port: u16, timeout: Duration) -> Result<()> {
    let url = format!("http://{host}:{port}/api/v1/healthz");
    let deadline = Instant::now() + timeout;
    let mut last_err: Option<String> = None;
    while Instant::now() < deadline {
        match reqwest::get(&url).await {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => {
                last_err = Some(format!("status {}", resp.status()));
            }
            Err(err) => {
                last_err = Some(err.to_string());
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("REST /api/v1/healthz never returned 200 at {url}: last_err={last_err:?}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn server_start_hosts_rest_and_fleet() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let ah_home = tmp.path();
    let acp_uds = ah_home.join("acp.sock");
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = ah_home.join("daemon.sock");
    let socket_dir = ah_home.join("sockets");
    let daemon_db = ah_home.join("daemon.sqlite");
    std::fs::create_dir_all(&socket_dir).context("create per-test socket dir")?;

    // Spawn `ah server start` with REST + fleet auto-allocated. We
    // also pass a single dummy ACP agent command so the access-point
    // doesn't bail out of `build_agent_commands` for lack of agents.
    // `--acp-standard-agents=false` keeps the test hermetic; explicit
    // tmpdir-rooted UDS paths keep us from colliding with the
    // platform-default `~/Library/Caches/io.agentharbor/daemon.sock`
    // that sibling tests may still own briefly during teardown.
    let mut cmd = Command::new(ah_bin());
    cmd.arg("server")
        .arg("start")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg("127.0.0.1:0")
        .arg("--acp-standard-agents=false")
        .arg("--acp-agent-cmd")
        .arg("/bin/echo")
        .arg("--acp-uds")
        .arg(&acp_uds)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_DAEMON_DB_PATH", &daemon_db)
        .env("AH_SOCKET_DIR", &socket_dir)
        // Run without recording aggregator-side bots/Telegram noise.
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    let child = cmd.spawn().context("spawn ah server start")?;

    // Cleanup guard: if we panic before the explicit kill, the OS will
    // still SIGKILL on drop.
    struct Guard(Option<std::process::Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut guard = Guard(Some(child));

    let pid = wait_for_pid_file_with_rest_and_fleet(&pid_file, READY_TIMEOUT)
        .await
        .context("PID file with REST and fleet endpoints should appear within readiness budget")?;
    let rest = pid.rest.clone().context("PID file should carry a REST endpoint")?;
    let fleet = pid.fleet.clone().context("PID file should carry a fleet endpoint")?;
    eprintln!(
        "ah server start published REST endpoint: {}:{}",
        rest.host, rest.port
    );
    eprintln!(
        "ah server start published fleet endpoint: {}:{}",
        fleet.host, fleet.port
    );

    // Verify REST is reachable.
    wait_for_health_ok(&rest.host, rest.port, Duration::from_secs(30))
        .await
        .context("REST health endpoint must respond")?;

    // Cleanly terminate and reap.
    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    // Drop guard explicitly so we don't double-kill in the impl.
    drop(guard);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn server_start_no_access_point_loop_hosts_rest_and_fleet() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let ah_home = tmp.path();
    let acp_uds = ah_home.join("daemon-acp.sock");
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = ah_home.join("daemon.sock");
    let socket_dir = ah_home.join("sockets");
    let daemon_db = ah_home.join("daemon.sqlite");
    std::fs::create_dir_all(&socket_dir).context("create per-test socket dir")?;

    let mut cmd = Command::new(ah_bin());
    cmd.arg("server")
        .arg("start")
        .arg("--no-access-point-loop")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg("127.0.0.1:0")
        .arg("--acp-uds")
        .arg(&acp_uds)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_DAEMON_DB_PATH", &daemon_db)
        .env("AH_SOCKET_DIR", &socket_dir)
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    let child = cmd.spawn().context("spawn ah server start daemon-mode fleet")?;

    struct Guard(Option<std::process::Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut guard = Guard(Some(child));

    let pid = wait_for_pid_file_with_rest_and_fleet(&pid_file, READY_TIMEOUT).await.context(
        "daemon-mode PID file with REST and fleet endpoints should appear within readiness budget",
    )?;
    let rest = pid.rest.clone().context("PID file should carry a REST endpoint")?;
    let fleet = pid.fleet.clone().context("PID file should carry a fleet endpoint")?;
    assert_eq!(
        pid.acp_sock.as_deref(),
        Some(acp_uds.as_path()),
        "daemon-mode --acp-uds should scope the ACP bridge socket"
    );
    eprintln!(
        "ah server start daemon-mode published REST endpoint: {}:{}",
        rest.host, rest.port
    );
    eprintln!(
        "ah server start daemon-mode published fleet endpoint: {}:{}",
        fleet.host, fleet.port
    );

    wait_for_health_ok(&rest.host, rest.port, Duration::from_secs(30))
        .await
        .context("daemon-mode REST health endpoint must respond")?;

    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    drop(guard);

    Ok(())
}
