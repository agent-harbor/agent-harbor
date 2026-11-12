// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Same rationale as `e2e.rs`: this file uses `Broker`/`Shim`/`BrokerContext`
// + `ah-fs-snapshots-daemon::client`, all of which are unix-only under the
// `lib.rs` gate.
#![cfg(unix)]

//! Sudo-Broker M7: broker daemon-routing end-to-end.
//!
//! Proves the broker, when a privileged `ah-fs-snapshots-daemon` is reachable
//! and `use_daemon` is set, routes an approved command through the daemon's
//! `RunElevated` path (minting + registering a single-use decision_token and
//! passing the shim's stdio FDs) instead of `sudo -n` — with an identical
//! terminal illusion (the child's output reaches the shim's stdout and the exit
//! code is faithful). Runs the daemon as the test user and targets the test
//! user's own identity (`sudo -u <self>`), so no privilege is required.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_fs_snapshots_daemon::server::{DaemonServer, DaemonState};
use ah_sudo_broker::{Broker, BrokerConfig, BrokerContext, Shim};

fn broker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah-sudo-broker"))
}

/// Fake sudo so `Broker::bind`'s `sudo -v` arming + keepalive succeed without
/// privilege. The daemon backend never execs sudo, but the broker still arms
/// the fallback credential on bind.
fn write_fake_sudo(dir: &Path) -> PathBuf {
    let path = dir.join("fake-sudo");
    let script = r#"#!/usr/bin/env bash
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
"#;
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(script.as_bytes()).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn current_username() -> String {
    // SAFETY: getpwuid returns a pointer to a static buffer or null; we read the
    // name only when non-null and copy it out immediately.
    unsafe {
        let uid = libc::geteuid();
        let pw = libc::getpwuid(uid);
        if pw.is_null() {
            return std::env::var("USER").unwrap_or_else(|_| "root".to_string());
        }
        std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
    }
}

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(path.exists(), "socket never appeared at {path:?}");
}

#[test]
fn e2e_broker_routes_approved_command_through_daemon() {
    // Serialize against other env-mutating broker tests in this crate.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let tmp = tempfile::tempdir().unwrap();

    // 1. Start a real daemon on its own Tokio runtime in a background thread.
    let daemon_sock = tmp.path().join("daemon.sock");
    let daemon_sock_for_thread = daemon_sock.clone();
    let log_dir = tmp.path().to_path_buf();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let daemon_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let state = Arc::new(DaemonState::new(
                "info".to_string(),
                false,
                log_dir,
                vec![],
                vec![],
            ));
            let mut server =
                DaemonServer::new(daemon_sock_for_thread, state).expect("daemon server");
            ready_tx.send(()).ok();
            let _ = server.run().await;
        });
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).expect("daemon thread started");
    wait_for_socket(&daemon_sock);

    // 2. Arm a broker pointed at the daemon (use_daemon + explicit socket).
    let broker = broker_bin();
    let shim = Shim::create(&broker).unwrap();
    let fake_sudo = write_fake_sudo(&shim.dir);
    unsafe { std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo) };

    let user = current_username();
    // Allowlist permits `echo` run as our own user. The canonical command the
    // policy matches is program + args; run-as is parsed from `-u`.
    let mut config = BrokerConfig::new(shim.socket_path.clone(), "echo *".to_string(), false);
    config.keepalive_secs = 1;
    config.use_daemon = true;
    config.daemon_socket = Some(daemon_sock.clone());
    let ctx = BrokerContext::new(&config, None, None).expect("ctx");
    let broker = Broker::bind_with(config, ctx).expect("broker bind + arm");
    let stop = broker.stop_flag();
    let serve = std::thread::spawn(move || {
        let _b = broker;
        let _ = _b.serve();
    });
    wait_for_socket(&shim.socket_path);

    // 3. Run `sudo -u <self> echo hello` through the shim. The broker routes it
    //    to the daemon's RunElevated path (target identity == test uid).
    let stub = shim.bin_dir.join("sudo");
    let out = Command::new(&stub)
        .args(["-u", &user, "echo", "daemon-hello"])
        .env("AH_SUDO_SOCKET", &shim.socket_path)
        .env("AH_SUDO_REAL_SUDO", &fake_sudo)
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &daemon_sock)
        .reliable_output()
        .expect("shim sudo runs");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "daemon-routed command should exit 0; stderr={stderr}"
    );
    assert_eq!(
        stdout.trim(),
        "daemon-hello",
        "stdout must carry the daemon-run command's output (terminal illusion); stderr={stderr}"
    );

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = serve.join();
    // Drop the daemon thread by aborting its runtime via process teardown; the
    // tempdir cleanup removes the sockets. Detach the daemon thread.
    drop(daemon_thread);
    shim.cleanup();
}
