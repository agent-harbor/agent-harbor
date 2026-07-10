// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC2 (C) smoke test: `ah daemon serve` is now a deprecation alias
//! that prints a warning at the very top of stderr and then
//! re-dispatches through the same unified-server runtime that
//! `ah server start --no-access-point-loop` uses.
//!
//! This test spawns `ah daemon serve --rest-port 0` as a child
//! process with a captured stderr pipe, polls the PID file until the
//! REST endpoint is advertised, and asserts BOTH:
//!
//! 1. The deprecation log line ("`ah daemon serve` is deprecated …")
//!    appears in the captured stderr (proves the warning fired).
//! 2. The REST `/api/v1/healthz` endpoint responds with 200 (proves
//!    the redispatched daemon actually bound REST).
//!
//! The PID file path is overridden via `AH_DAEMON_PID_FILE` so the
//! test stays hermetic and never collides with a real
//! `~/.local/state/agent-harbor/server.pid`.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use anyhow::{Context, Result, bail};
use tempfile::Builder;

const READY_TIMEOUT: Duration = Duration::from_secs(120);
type SharedLog = Arc<Mutex<File>>;

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn create_log_file(prefix: &str) -> Result<(SharedLog, PathBuf)> {
    let temp_file = Builder::new().prefix(prefix).tempfile().context("create log file")?;
    let (file, path) =
        temp_file.keep().map_err(|err| anyhow::anyhow!("persist log file: {err}"))?;
    Ok((Arc::new(Mutex::new(file)), path))
}

fn log_line(log: &SharedLog, line: impl AsRef<str>) {
    if let Ok(mut file) = log.lock() {
        let _ = writeln!(file, "{}", line.as_ref());
    }
}

fn log_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

fn captured_tail(captured: &Arc<Mutex<Vec<String>>>, max_lines: usize) -> Vec<String> {
    let captured = captured.lock().unwrap();
    let start = captured.len().saturating_sub(max_lines);
    captured[start..].to_vec()
}

async fn wait_for_pid_file_with_rest_or_child_exit(
    child: &mut Child,
    path: &std::path::Path,
    timeout: Duration,
    captured: &Arc<Mutex<Vec<String>>>,
    log_path: &Path,
) -> Result<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() {
                    return Ok(parsed);
                }
            }
        }
        if let Some(status) = child.try_wait().context("poll daemon child")? {
            bail!(
                "daemon exited before publishing REST endpoint; status={status}; log={} size={} bytes; tail={:?}",
                log_path.display(),
                log_size(log_path),
                captured_tail(captured, 20)
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!(
        "timed out waiting for PID file with REST endpoint {}; log={} size={} bytes; tail={:?}",
        path.display(),
        log_path.display(),
        log_size(log_path),
        captured_tail(captured, 20)
    )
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
async fn ah_daemon_serve_alias_warns_and_redispatches() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let runtime_tmp = Builder::new()
        .prefix("ah-daemon-serve-alias-runtime-")
        .tempdir_in("/tmp")
        .context("create socket-safe runtime tempdir")?;
    let ah_home = tmp.path();
    let runtime_root = runtime_tmp.path();
    let daemon_db = ah_home.join("daemon.sqlite");
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = runtime_root.join("daemon.sock");
    let socket_dir = runtime_root.join("sockets");
    let xdg_config_home = ah_home.join("xdg-config");
    let xdg_data_home = ah_home.join("xdg-data");
    let xdg_state_home = ah_home.join("xdg-state");
    std::fs::create_dir_all(&socket_dir).context("create per-test socket dir")?;
    let (log, log_path) = create_log_file("ah-daemon-serve-alias-")?;
    log_line(&log, format!("pid_file={}", pid_file.display()));
    log_line(&log, format!("control_sock={}", control_sock.display()));
    log_line(&log, format!("daemon_db={}", daemon_db.display()));

    let mut cmd = Command::new(ah_bin());
    cmd.arg("daemon")
        .arg("serve")
        .arg("--rest-port")
        .arg("0")
        .arg("--pid-file")
        .arg(&pid_file)
        .arg("--control-sock")
        .arg(&control_sock)
        .arg("--no-acp")
        .arg("--no-recording")
        .arg("--idle-timeout")
        .arg("60")
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_DB_PATH", &daemon_db)
        .env("AH_SOCKET_DIR", &socket_dir)
        .env("XDG_CONFIG_HOME", &xdg_config_home)
        .env("XDG_DATA_HOME", &xdg_data_home)
        .env("XDG_STATE_HOME", &xdg_state_home)
        .env("AH_OPERATIONS_WORKER_INTERVAL_SECS", "3600")
        .env("AH_RECONCILE_INTERVAL_SECS", "3600")
        .env("RUST_LOG", "info")
        // The campaign harness sets AH_LOG_FILE for the parent process.
        // This test verifies the user-visible deprecation warning on stderr,
        // so keep the child on console logging instead of inheriting that file.
        .env_remove("AH_LOG_FILE")
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .env_remove("NOMAD_ADDR")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().context("spawn ah daemon serve")?;

    // Capture stderr in a background thread so we can match startup markers
    // without blocking the test on the daemon's long-lived stderr.
    let stderr = child.stderr.take().context("child stderr handle")?;
    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_for_thread = captured.clone();
    let log_for_thread = log.clone();
    let stderr_thread = std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(|line| line.ok()) {
            log_line(&log_for_thread, &line);
            captured_for_thread.lock().unwrap().push(line);
        }
    });

    // Cleanup guard.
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

    let pid = wait_for_pid_file_with_rest_or_child_exit(
        guard.0.as_mut().context("daemon child guard")?,
        &pid_file,
        READY_TIMEOUT,
        &captured,
        &log_path,
    )
    .await
    .context("PID file with REST endpoint should appear within readiness budget")?;
    let rest = pid.rest.clone().context("PID file should carry a REST endpoint")?;

    wait_for_health_ok(&rest.host, rest.port, Duration::from_secs(30))
        .await
        .context("REST health endpoint must respond after the alias redispatch")?;
    assert!(
        daemon_db.exists(),
        "daemon alias must create its SQLite DB under the test-isolated AH_HOME; expected {}",
        daemon_db.display()
    );

    // Now assert the deprecation banner showed up. We use `contains`
    // on the captured lines so log-format tweaks (timestamps, target
    // formatting) don't break the check.
    let saw_banner = {
        let captured = captured.lock().unwrap();
        captured.iter().any(|line| line.contains("`ah daemon serve` is deprecated"))
    };
    assert!(
        saw_banner,
        "expected the deprecation banner in captured stderr; log={} size={} bytes; tail={:?}",
        log_path.display(),
        log_size(&log_path),
        captured_tail(&captured, 20)
    );

    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    drop(guard);
    let _ = stderr_thread.join();

    Ok(())
}
