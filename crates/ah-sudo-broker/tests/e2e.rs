// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for the M1 PATH-shim broker.
//!
//! These exercise the full round-trip — shim `sudo` script → `ah-sudo-broker
//! client` → Unix socket (real `SCM_RIGHTS` FD passing) → policy engine → fake
//! `sudo` → target command → exit status — with NO real privilege.
//!
//! The "real sudo" is injected via `AH_SUDO_REAL_SUDO`, pointed at a fake
//! `sudo` shell script that simply `exec`s its non-flag arguments (ignoring
//! `-n`/`-v`/`-k`/`-u`/`--`). This means `sudo -v` (arming) and `sudo -n -v`
//! (keepalive) succeed trivially, and `sudo -n -- echo hello` runs `echo
//! hello`.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use ah_sudo_broker::{Broker, BrokerConfig, Keepalive, Shim, refresh_sudo};

/// Serializes tests that mutate the process-global `AH_SUDO_REAL_SUDO` env var
/// (the broker's in-process `sudo -v`/keepalive read it). Integration tests in
/// one file share a process, so parallel env mutation would race.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Absolute path to the built `ah-sudo-broker` binary under test.
fn broker_bin() -> PathBuf {
    // CARGO_BIN_EXE_<name> is set by cargo for integration tests.
    PathBuf::from(env!("CARGO_BIN_EXE_ah-sudo-broker"))
}

/// Write a fake `sudo` that execs its first non-flag argument with the rest.
/// It tolerates the flags the broker emits: `-n`, `-v`, `-k`, `-u USER`, `--`.
/// Standalone `-v`/`-k` (arming/keepalive/disarm) simply exit 0.
fn write_fake_sudo(dir: &Path) -> PathBuf {
    let path = dir.join("fake-sudo");
    let script = r#"#!/usr/bin/env bash
# Fake sudo for tests: strip sudo front-end flags, then exec the target.
args=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    -n|-k|-v) shift ;;
    -u) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done
# Anything before `--` that was a standalone validate/reset (no command) -> ok.
if [[ $# -eq 0 ]]; then
  exit 0
fi
exec "$@"
"#;
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(script.as_bytes()).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Spin up a broker (with the fake sudo armed) on the shim's socket and return
/// a guard that joins the serve thread on drop. The fake sudo path is exported
/// in this process's env so `Broker::bind` (which calls `sudo -v`) and the
/// keepalive use it too.
struct RunningBroker {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RunningBroker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn start_broker(socket: PathBuf, allowlist: &str, allow_dynamic: bool) -> RunningBroker {
    let mut config = BrokerConfig::new(socket, allowlist.to_string(), allow_dynamic);
    config.keepalive_secs = 1;
    let broker = Broker::bind(config).expect("broker should bind and arm with fake sudo");
    let stop = broker.stop_flag();
    let handle = std::thread::spawn(move || {
        // Keep the broker alive for the duration of serve(); dropping it here
        // disarms and removes the socket.
        let _broker = broker;
        let _ = _broker.serve();
    });
    RunningBroker {
        stop,
        handle: Some(handle),
    }
}

/// Wait until the socket file appears (broker is listening).
fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(path.exists(), "broker socket never appeared at {path:?}");
}

/// Invoke the shim's `sudo` stand-in with the given args, returning the child's
/// output. The env wires the socket + fake sudo so the client + broker round-trip
/// works without privilege.
fn run_shim_sudo(shim: &Shim, fake_sudo: &Path, args: &[&str]) -> std::process::Output {
    let stub = shim.bin_dir.join("sudo");
    Command::new(&stub)
        .args(args)
        .env("AH_SUDO_SOCKET", &shim.socket_path)
        .env("AH_SUDO_REAL_SUDO", fake_sudo)
        .output()
        .expect("shim sudo should execute")
}

#[test]
fn e2e_shim_runs_allowlisted_sudo() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker = broker_bin();
    let shim = Shim::create(&broker).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);

    // Arm the broker process env with the fake sudo (used by `sudo -v`).
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let _running = start_broker(shim.socket_path.clone(), "echo *", false);
    wait_for_socket(&shim.socket_path);

    let out = run_shim_sudo(&shim, &fake_sudo, &["echo", "hello"]);

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "allowlisted sudo should exit 0; stderr={stderr}"
    );
    assert_eq!(
        stdout.trim(),
        "hello",
        "stdout should carry the command output"
    );

    shim.cleanup();
}

#[test]
fn e2e_shim_denies_unlisted_without_dynamic() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let broker = broker_bin();
    let shim = Shim::create(&broker).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    // Allowlist permits only `echo`; `id` is not listed and dynamic is off.
    let _running = start_broker(shim.socket_path.clone(), "echo *", false);
    wait_for_socket(&shim.socket_path);

    // Use a marker file the command would touch if it (wrongly) ran.
    let marker = shim.dir.join("RAN");
    let touch = format!("touch {}", marker.display());
    let out = run_shim_sudo(&shim, &fake_sudo, &["sh", "-c", &touch]);

    let code = out.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        code, 126,
        "non-allowlisted command must exit 126; stderr={stderr}"
    );
    assert!(
        stderr.contains("denied by policy"),
        "stderr should carry the policy deny message, got: {stderr}"
    );
    assert!(
        !marker.exists(),
        "the denied command must NOT have run (marker file present)"
    );

    shim.cleanup();
}

/// A fake sudo that records every `-n -v` refresh by appending a line to a file,
/// and otherwise behaves like the standard fake sudo.
fn write_recording_sudo(dir: &Path, record: &Path) -> PathBuf {
    let path = dir.join("recording-sudo");
    let script = format!(
        r#"#!/usr/bin/env bash
# Record keepalive refreshes: `sudo -n -v` (and `sudo -v`).
if [[ "$*" == *"-v"* ]]; then
  echo refresh >> {record}
  exit 0
fi
# Strip front-end flags then exec the target (parity with the plain fake).
args=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    -n|-k|-v) shift ;;
    -u) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done
[[ $# -eq 0 ]] && exit 0
exec "$@"
"#,
        record = shell_single_quote(&record.to_string_lossy())
    );
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(script.as_bytes()).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[test]
fn test_arming_keepalive_refreshes_timestamp() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("refreshes.log");
    let fake = write_recording_sudo(dir.path(), &record);

    // Point the keepalive's `refresh_sudo` (which runs `sudo -n -v`) at the
    // recording fake. A short interval keeps the test fast (no 60s sleep).
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake) };

    let expired = Arc::new(AtomicBool::new(false));
    let ka = Keepalive::spawn(
        Duration::from_millis(20),
        Arc::clone(&expired),
        refresh_sudo,
    );

    // Wait for at least 2 recorded refreshes (proves the schedule fired and the
    // real `sudo -n -v` path ran), bounded by a generous deadline.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut count = 0usize;
    while Instant::now() < deadline {
        if let Ok(contents) = std::fs::read_to_string(&record) {
            count = contents.lines().filter(|l| l.trim() == "refresh").count();
            if count >= 2 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    ka.stop();

    assert!(
        count >= 2,
        "keepalive should have invoked `sudo -n -v` at least twice, recorded {count}"
    );
    assert!(
        !expired.load(std::sync::atomic::Ordering::Relaxed),
        "successful refreshes must not mark the credential expired"
    );
}
