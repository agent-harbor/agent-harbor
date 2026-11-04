// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon a test starts without choosing a REST port binds one the
//! operating system assigns, not one of the default range 3001..=3100 that
//! every daemon on the host probes
//! (`specs/Agent-Harbor-GUI.md` § "Port Allocation Strategy").
//!
//! The defect this guards against
//! (`issues/2026-11-03-test-daemons-share-the-default-rest-port-range-with-every-daemon-on-the-host.org`):
//! only the tests that remembered to set `AH_REST_PORT=0` kept their daemons
//! out of that range. The rest — every test that starts a daemon directly or
//! through a command that auto-starts one (`ah claude`, `ah credentials status`) —
//! competed with each other and with every leaked test daemon on the host,
//! and could not bind a REST port at all once all hundred ports were
//! held. The runner now exports `AH_REST_PORT=0` to every test process (the
//! `isolate-rest-port` setup script in `.config/nextest.toml`).
//!
//! So these tests set no REST port of their own: each daemon inherits the
//! test process's `AH_REST_PORT`, or its absence, exactly as a test that
//! forgot it would. Everything else lives in a [`PrivateDaemon`] namespace,
//! whose `Drop` and owner watchdog stop the daemon.
//!
//! # Mocks
//!
//! None: the real `ah` binary, its real on-demand spawn and its real REST
//! listener.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;
use private_daemon::PrivateDaemon;

/// The range a daemon probes when no REST port is chosen for it.
const DEFAULT_REST_RANGE: std::ops::RangeInclusive<u16> = 3001..=3100;
/// A cold daemon start runs the database migrations; on a loaded shared
/// host that takes tens of seconds.
const READY_WITHIN: Duration = Duration::from_secs(150);

/// A short namespace root under `/tmp`: the control socket must fit `SUN_LEN`.
fn namespace_root() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-rpt-")
        .tempdir_in("/tmp")
        .expect("create the namespace directory")
}

/// `ah` pointed at `daemon`'s namespace, with the REST port left as the
/// test process has it.
fn ah_in(daemon: &PrivateDaemon) -> Command {
    let home = daemon.home();
    let mut command = Command::new(private_daemon::ah_binary());
    daemon.configure(&mut command);
    // `configure` chooses port 0. This test is about a daemon whose test did
    // not, so it gets what the test process has.
    match std::env::var_os("AH_REST_PORT") {
        Some(inherited) => command.env("AH_REST_PORT", inherited),
        None => command.env_remove("AH_REST_PORT"),
    };
    for dir in [
        "h",
        "xdg-config",
        "xdg-state",
        "xdg-data",
        "xdg-cache",
        "run",
    ] {
        std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
    }
    command
        .env("HOME", home.join("h"))
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}

/// What `ah` wrote to stderr, and the daemon's log, for a failure message.
fn evidence(daemon: &PrivateDaemon, stderr: &Path) -> String {
    let tail = |path: &Path| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(20)..].join("\n")
    };
    format!(
        "AH_REST_PORT in the test process: {:?}\n--- {} (tail) ---\n{}\n--- {} (tail) ---\n{}",
        std::env::var_os("AH_REST_PORT"),
        stderr.display(),
        tail(stderr),
        daemon.log_file().display(),
        tail(&daemon.log_file()),
    )
}

/// How long a daemon may take to publish its pid file once the command that
/// started it has exited.
const AFTER_LAUNCHER_EXIT: Duration = Duration::from_secs(15);

/// The REST port the namespace's daemon advertises in its pid file, once it
/// does. `launcher` is the process that starts it: the daemon itself, or a
/// command that auto-starts it and may exit first.
fn advertised_rest_port(daemon: &PrivateDaemon, launcher: &mut Child, stderr: &Path) -> u16 {
    let deadline = Instant::now() + READY_WITHIN;
    let mut launcher_exited: Option<Instant> = None;
    loop {
        if let Ok(Some(record)) = read_pid_file_opt(&daemon.pid_file()) {
            if let Some(rest) = record.rest {
                return rest.port;
            }
        }
        if launcher_exited.is_none() && matches!(launcher.try_wait(), Ok(Some(_))) {
            launcher_exited = Some(Instant::now());
        }
        if let Some(exited) = launcher_exited {
            assert!(
                exited.elapsed() < AFTER_LAUNCHER_EXIT,
                "the launcher exited and no daemon advertised a REST port\n{}",
                evidence(daemon, stderr)
            );
        }
        assert!(
            Instant::now() < deadline,
            "no daemon advertised a REST port within {READY_WITHIN:?}\n{}",
            evidence(daemon, stderr)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn assert_outside_the_default_range(port: u16, daemon: &PrivateDaemon, stderr: &Path) {
    assert!(
        port != 0 && !DEFAULT_REST_RANGE.contains(&port),
        "a test daemon must not take a port of the default range {DEFAULT_REST_RANGE:?}, \
         which every daemon on the host probes; it bound {port}\n{}",
        evidence(daemon, stderr)
    );
}

/// `ah server start`, as a test harness runs it, with no `--rest-port`.
#[test]
fn a_daemon_a_test_starts_without_a_rest_port_binds_one_outside_the_default_range() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let stderr = root.path().join("server.stderr");
    let mut server = ah_in(&daemon)
        .args(["server", "start", "--no-access-point-loop", "--acp-uds"])
        .arg(root.path().join("acp.sock"))
        .stderr(std::fs::File::create(&stderr).expect("create the stderr log"))
        // Detached, as the auto-daemonization spawner's `setsid()` detaches it.
        .process_group(0)
        .spawn()
        .expect("spawn ah server start");

    let port = advertised_rest_port(&daemon, &mut server, &stderr);
    daemon.stop();
    let _ = server.kill();
    let _ = server.wait();
    assert_outside_the_default_range(port, &daemon, &stderr);
}

/// `ah credentials status`, which finds no daemon and starts one with the
/// on-demand spawn recipe (`rest_cli::local_daemon_ensure_options`) that the
/// `ah <agent>` launches use too. That recipe names no REST port.
#[test]
fn a_daemon_an_ah_command_auto_starts_binds_a_rest_port_outside_the_default_range() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let stderr = root.path().join("status.stderr");
    let mut status = ah_in(&daemon)
        .args(["credentials", "status"])
        .stderr(std::fs::File::create(&stderr).expect("create the stderr log"))
        .spawn()
        .expect("spawn ah credentials status");

    let port = advertised_rest_port(&daemon, &mut status, &stderr);
    daemon.stop();
    let _ = status.kill();
    let _ = status.wait();
    assert_outside_the_default_range(port, &daemon, &stderr);
}
