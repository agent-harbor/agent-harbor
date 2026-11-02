// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test process that is killed takes the daemon of its `PrivateDaemon`
//! namespace (`common/private_daemon.rs`) with it.
//!
//! The defect this guards against
//! (`issues/2026-11-01-a-killed-ah-cli-test-leaves-its-private-daemon-running-indefinitely.org`):
//! the daemon a command auto-starts is detached with `setsid()` and has no
//! idle timeout, and `PrivateDaemon`'s `Drop` was the only thing that stopped
//! it. A test ended by a signal (a nextest `slow-timeout`, Ctrl-C) runs no
//! destructor, and one such daemon ran for a week.
//!
//! The test runs this binary again as the "owner" (the case
//! [`owner_holds_a_running_daemon`], which does nothing unless
//! [`OWNER_HOME_ENV`] names its namespace). The owner opens a `PrivateDaemon`,
//! starts the real `ah server start --no-access-point-loop` in it in a
//! process group of its own (as the auto-daemonization spawner's `setsid()`
//! detaches it), waits until the daemon has written its pid file, says so,
//! and sleeps. The test then kills the owner with `SIGKILL`, which no code
//! can intercept, and expects the daemon to be gone within
//! [`DAEMON_GONE_WITHIN`].
//!
//! # Mocks
//!
//! None: the daemon is the real `ah` binary, and the owner is a real test
//! process holding the real harness.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use private_daemon::PrivateDaemon;

/// Names the owner's namespace; unset, the owner case is a no-op.
const OWNER_HOME_ENV: &str = "AH_TEST_PRIVATE_DAEMON_OWNER_HOME";
/// The file the owner writes once its daemon is running.
const READY_FILE: &str = "owner-ready";
/// How long the owner may take to have a running daemon.
const READY_WITHIN: Duration = Duration::from_secs(90);
/// How long the daemon may outlive its killed owner: the watchdog's one-second
/// poll plus the daemon's own shutdown, with margin for a loaded host.
const DAEMON_GONE_WITHIN: Duration = Duration::from_secs(20);

/// The daemon's pid, from the namespace's pid file
/// (`ah_server::pidfile::DaemonPidFile`).
fn daemon_pid(daemon: &PrivateDaemon) -> Option<u32> {
    let raw = std::fs::read_to_string(daemon.pid_file()).ok()?;
    let record: serde_json::Value = serde_json::from_str(&raw).ok()?;
    record.get("pid")?.as_u64().and_then(|pid| u32::try_from(pid).ok())
}

/// Whether `pid` is a running process (a zombie is not).
fn running(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // The state follows the parenthesized command name.
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z')),
        Err(_) if Path::new("/proc/self/stat").exists() => false,
        // No procfs (macOS): `kill -0`.
        Err(_) => Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success()),
    }
}

/// The owner: a namespace with a running, detached daemon, then sleep until
/// killed.
#[test]
fn owner_holds_a_running_daemon() {
    let Some(home) = std::env::var_os(OWNER_HOME_ENV) else {
        return;
    };
    let home = Path::new(&home);
    let daemon = PrivateDaemon::new(home);
    let mut command = Command::new(private_daemon::ah_binary());
    daemon.configure(&mut command);
    for dir in ["h", "xdg-config", "xdg-state", "xdg-data", "xdg-cache"] {
        std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
    }
    let log = std::fs::File::create(home.join("ah.log")).expect("create the log");
    command
        .env("HOME", home.join("h"))
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .args(["server", "start", "--no-access-point-loop", "--acp-uds"])
        .arg(home.join("acp.sock"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        // Detached from the owner's group, as `setsid()` detaches the daemon
        // the auto-daemonization spawner starts.
        .process_group(0);
    let mut server = command.spawn().expect("spawn ah server start");
    let deadline = Instant::now() + READY_WITHIN;
    while daemon_pid(&daemon).is_none() {
        assert!(Instant::now() < deadline, "the daemon wrote no pid file");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::write(home.join(READY_FILE), "").expect("write the ready file");
    // The test kills this process long before the sleep ends. Were it to
    // end, the namespace stops the daemon and its exit is reaped.
    std::thread::sleep(Duration::from_secs(600));
    drop(daemon);
    let _ = server.wait();
}

/// Kill the owner with `SIGKILL`; its daemon is gone within
/// [`DAEMON_GONE_WITHIN`].
#[test]
fn a_killed_owner_takes_its_daemon_with_it() {
    if std::env::var_os(OWNER_HOME_ENV).is_some() {
        return;
    }
    // Short, under /tmp: the control socket path must fit `SUN_LEN`.
    let root = tempfile::Builder::new()
        .prefix("ah-pdod-")
        .tempdir_in("/tmp")
        .expect("create the namespace directory");
    let home = root.path();
    let mut owner = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "owner_holds_a_running_daemon", "--nocapture"])
        .env(OWNER_HOME_ENV, home)
        .stdin(Stdio::null())
        .spawn()
        .expect("spawn the owner");
    let deadline = Instant::now() + READY_WITHIN;
    while !home.join(READY_FILE).exists() {
        if let Some(status) = owner.try_wait().expect("poll the owner") {
            panic!("the owner ended ({status}) before its daemon ran");
        }
        if Instant::now() >= deadline {
            let _ = owner.kill();
            let _ = owner.wait();
            // A daemon that started late is this namespace's to stop.
            drop(PrivateDaemon::new(home));
            panic!("the owner's daemon did not start within {READY_WITHIN:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // A namespace handle that does not start a daemon: it only reads the pid
    // file, and stops the daemon below if the harness did not.
    let namespace = PrivateDaemon::new(home);
    let pid = daemon_pid(&namespace).expect("the daemon's pid");
    assert!(
        running(pid),
        "the daemon {pid} runs before its owner is killed"
    );

    owner.kill().expect("SIGKILL the owner");
    owner.wait().expect("reap the owner");

    let deadline = Instant::now() + DAEMON_GONE_WITHIN;
    while running(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let outlived = running(pid);
    // Stop it here whatever the outcome, so a failure leaks nothing.
    namespace.stop();
    assert!(
        !outlived,
        "the daemon {pid} still ran {DAEMON_GONE_WITHIN:?} after its owner was killed"
    );
}
