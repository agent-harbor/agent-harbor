// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! LR1 integration tests for the enrollment-daemon idle-shutdown
//! trigger.
//!
//! Covers two entries from
//! `specs/Public/Legacy-Retirement-Integration.plan.org §LR1.Verification`:
//!
//! - `idle_executor_self_terminates_after_window` — when started with
//!   `--idle-shutdown=500ms`, the daemon detects no activity past the
//!   window, broadcasts Goodbye, and exits 0 with the structured
//!   `event=idle_shutdown` log line. The on-disk `enrollments.toml`
//!   is unchanged.
//!
//! - `idle_shutdown_never_keeps_daemon_alive` — when started with
//!   `--idle-shutdown=never`, the ticker is disabled and the daemon
//!   stays running well past 5x the default window.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::{TempDir, tempdir};

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

fn socket_safe_runtime_tempdir() -> TempDir {
    // The campaign harness can set TMPDIR to a deep `.agent-harbor`
    // path. Runtime roots here contain Unix-domain sockets, so keep
    // them under a short directory and leave state/log isolation in
    // the regular per-test tempdir.
    tempfile::Builder::new()
        .prefix("ah-enroll-idle-runtime-")
        .tempdir_in("/tmp")
        .expect("create socket-safe runtime tempdir")
}

struct DaemonGuard {
    child: Option<Child>,
    pub socket: PathBuf,
    pub state_dir: PathBuf,
    log_path: PathBuf,
}

impl DaemonGuard {
    /// Spawn the daemon with the supplied `--idle-shutdown` spec.
    fn spawn(state_root: &Path, runtime_root: &Path, idle_shutdown: &str) -> Self {
        let state_dir = state_root.join("agent-harbor").join("enrollment-daemon");
        std::fs::create_dir_all(&state_dir).expect("mkdir state");
        let socket = runtime_root.join("agent-harbor").join("enrollment-daemon.ctl.sock");
        std::fs::create_dir_all(socket.parent().unwrap()).expect("mkdir runtime");
        // `ah server` redirects tracing to `acp-access-point.log` under
        // the standard log path. Pin it to a per-test file via
        // `AH_LOG_FILE` so the assertions can read the structured
        // `event=idle_shutdown` markers the daemon emits at shutdown.
        let log_path = state_root.join("daemon.log");
        // Keep file handles for stdout/stderr too, so anything that
        // bypasses the tracing subscriber (e.g. early panics, eprintln)
        // still ends up adjacent to the structured log.
        let raw_path = state_root.join("daemon.raw.log");
        let log = std::fs::File::create(&raw_path).expect("create raw log");
        let log_err = log.try_clone().expect("clone log");

        let child = Command::new(ah_bin())
            .args([
                "server",
                "enrollment-agent",
                "--state-dir",
                state_dir.to_str().unwrap(),
                "--control-socket",
                socket.to_str().unwrap(),
                "--dev-mode-allow-missing-groups",
                "--idle-shutdown",
                idle_shutdown,
            ])
            .env("XDG_STATE_HOME", state_root)
            .env("XDG_RUNTIME_DIR", runtime_root)
            .env("RUST_LOG", "info")
            .env("AH_LOG_FILE", &log_path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .spawn()
            .expect("spawn enrollment-agent");

        wait_for(&socket, Duration::from_secs(10)).expect("daemon socket");
        wait_for_ready(&socket, Duration::from_secs(5)).expect("daemon ready");

        Self {
            child: Some(child),
            socket,
            state_dir,
            log_path,
        }
    }

    fn registry_path(&self) -> PathBuf {
        self.state_dir.join("enrollments.toml")
    }

    fn read_log(&self) -> String {
        let primary = std::fs::read_to_string(&self.log_path).unwrap_or_default();
        let raw =
            std::fs::read_to_string(self.log_path.with_extension("raw.log")).unwrap_or_default();
        // Prefix-tag the raw section so a reader can tell the streams
        // apart when both have content. The assertions match substrings
        // either way.
        format!("--- AH_LOG_FILE ---\n{primary}\n--- raw stdio ---\n{raw}")
    }

    /// Block until the child exits or `dur` elapses. Returns `Some(status)`
    /// when the child exited; `None` on timeout.
    fn wait_for_exit(&mut self, dur: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + dur;
        loop {
            if let Some(child) = &mut self.child {
                if let Ok(Some(status)) = child.try_wait() {
                    return Some(status);
                }
            } else {
                return None;
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        // If the daemon is still running, send a shutdown verb so it
        // can clean up sockets. If the verb fails (the daemon may
        // already be gone), kill the child.
        if let Some(child) = &mut self.child {
            let _ = send_request(
                &self.socket,
                serde_json::json!({"verb": "shutdown"}),
                Duration::from_secs(2),
            );
            let exit_deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < exit_deadline {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    _ => std::thread::sleep(Duration::from_millis(50)),
                }
            }
            let _ = child.kill();
        }
        // Dump log on test failure aid.
        if std::thread::panicking() {
            let log = self.read_log();
            eprintln!("---- daemon log ----\n{log}\n---- end daemon log ----");
        }
    }
}

fn wait_for(path: &Path, dur: Duration) -> Result<(), String> {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("path did not appear: {}", path.display()))
}

fn wait_for_ready(socket: &Path, dur: Duration) -> Result<(), String> {
    let deadline = Instant::now() + dur;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match send_request(
            socket,
            serde_json::json!({"verb": "status"}),
            Duration::from_millis(500),
        ) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = e,
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("daemon never accepted status verb: {last_err}"))
}

fn send_request(socket: &Path, req: Value, timeout: Duration) -> Result<Value, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(socket).map_err(|e| format!("connect: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let payload = serde_json::to_vec(&req).map_err(|e| format!("serialize: {e}"))?;
    let len = (payload.len() as u32).to_be_bytes();
    stream.write_all(&len).map_err(|e| format!("write len: {e}"))?;
    stream.write_all(&payload).map_err(|e| format!("write payload: {e}"))?;
    stream.flush().map_err(|e| format!("flush: {e}"))?;

    let mut resp_len = [0u8; 4];
    stream.read_exact(&mut resp_len).map_err(|e| format!("read len: {e}"))?;
    let n = u32::from_be_bytes(resp_len) as usize;
    let mut resp = vec![0u8; n];
    stream.read_exact(&mut resp).map_err(|e| format!("read payload: {e}"))?;
    serde_json::from_slice(&resp).map_err(|e| format!("parse: {e}"))
}

#[test]
fn idle_executor_self_terminates_after_window() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = socket_safe_runtime_tempdir();

    // Snapshot the (absent) on-disk registry before the daemon
    // starts; we assert it's untouched after the idle shutdown so
    // the trigger is purely a quiesce signal, not a "delete the
    // registry" path.
    let mut daemon = DaemonGuard::spawn(xdg_state.path(), xdg_runtime.path(), "500ms");
    let registry = daemon.registry_path();
    let pre_meta = std::fs::metadata(&registry).ok();
    assert!(
        pre_meta.is_none() || pre_meta.as_ref().unwrap().len() <= 32,
        "registry must be absent or near-empty at start"
    );

    // Confirm the daemon answers status before the window elapses.
    let resp = send_request(
        &daemon.socket,
        serde_json::json!({"verb": "status"}),
        Duration::from_millis(500),
    )
    .expect("status while running");
    assert_eq!(resp["kind"], "status");

    // Wait ~5x the window. The idle ticker polls every (window/3 + 5ms)
    // ≈ 170ms, so within a few hundred ms the trigger fires.
    let exit_status = daemon
        .wait_for_exit(Duration::from_secs(10))
        .expect("daemon must exit within 10s of the idle window");
    assert!(
        exit_status.success(),
        "expected daemon to exit 0, got {exit_status:?}"
    );

    // Verify the structured log line was emitted. The first
    // observation comes from the ticker itself; the run-loop also
    // emits a second `event=idle_shutdown` line as it tears down.
    let log = daemon.read_log();
    assert!(
        log.contains("idle_shutdown") && log.contains("goodbye"),
        "log must contain both `idle_shutdown` and `goodbye` markers; full log:\n{log}"
    );

    // The registry file must be unchanged (still absent, or a length
    // not exceeding the pre-check). This guards against the idle
    // trigger accidentally rewriting on-disk state.
    let post_meta = std::fs::metadata(&registry).ok();
    match (pre_meta, post_meta) {
        (None, None) => {}
        (Some(pre), Some(post)) => {
            assert_eq!(
                pre.len(),
                post.len(),
                "registry file size changed across idle shutdown"
            );
        }
        (None, Some(post)) => {
            panic!(
                "registry file appeared during idle shutdown (size={})",
                post.len()
            );
        }
        (Some(_), None) => {
            panic!("registry file disappeared during idle shutdown");
        }
    }

    // Prevent Drop from trying to kill an already-exited child.
    daemon.child = None;
}

#[test]
fn idle_shutdown_never_keeps_daemon_alive() {
    let xdg_state = tempdir().expect("tempdir");
    let xdg_runtime = socket_safe_runtime_tempdir();

    let mut daemon = DaemonGuard::spawn(xdg_state.path(), xdg_runtime.path(), "never");

    // Sleep for ~750ms — 5x the LR1 happy-path window (150ms) used by
    // the other test, comfortably long enough to catch a stray
    // trigger.
    std::thread::sleep(Duration::from_millis(750));

    // The daemon must still be running.
    let exit = daemon.child.as_mut().expect("child handle").try_wait().expect("try_wait");
    assert!(
        exit.is_none(),
        "daemon must still be running with --idle-shutdown=never; got {exit:?}"
    );

    // And the control socket must still accept `status`.
    let resp = send_request(
        &daemon.socket,
        serde_json::json!({"verb": "status"}),
        Duration::from_millis(500),
    )
    .expect("status while running");
    assert_eq!(resp["kind"], "status");
}
