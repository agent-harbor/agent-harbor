// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-demand daemon spawn runs the hidden `ah daemon serve
//! --daemon-child`, and the daemon it starts writes no deprecation banner
//! (`specs/Auto-Daemonization.md` AD-AREQ7, operator decision of 2026-11-17;
//! `specs/CLI/server.md` § Planned Changes says how a spawn is told apart).
//!
//! `ah daemon serve` tells a person who runs it that it is deprecated. Before
//! the decision every on-demand spawn wrote that notice into the daemon's log,
//! where nobody can act on it, and one spawner ran `ah server start
//! --no-access-point-loop` instead, the argv another spec named.
//!
//! # Mocks
//!
//! None: the real `ah` binary, its real on-demand spawn (`ah credentials
//! status`, which finds no daemon and starts one with the recipe the `ah
//! <agent>` launches use), and the real daemon, in a [`PrivateDaemon`]
//! namespace whose `Drop` and owner watchdog stop it.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;
use ah_process_output::ReliableOutput as _;
use private_daemon::PrivateDaemon;

/// What the banner of `crates/ah-cli/src/daemon/serve.rs` says, and nothing
/// else a daemon writes.
const BANNER: &str = "`ah daemon serve` is deprecated";
/// A cold daemon start runs the database migrations; on a loaded shared host
/// that takes tens of seconds.
const READY_WITHIN: Duration = Duration::from_secs(150);

/// A short namespace root under `/tmp`: the control socket must fit `SUN_LEN`.
fn namespace_root() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-ods-")
        .tempdir_in("/tmp")
        .expect("create the namespace directory")
}

/// `ah` pointed at `daemon`'s namespace, with a home of its own.
fn ah_in(daemon: &PrivateDaemon) -> Command {
    let home = daemon.home();
    let mut command = Command::new(private_daemon::ah_binary());
    daemon.configure(&mut command);
    for dir in ["h", "xdg-config", "xdg-data", "xdg-cache", "run"] {
        std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
    }
    command
        .env("HOME", home.join("h"))
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env_remove("TMUX")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The launcher's stderr and the daemon's log, for a failure message.
fn evidence(daemon: &PrivateDaemon, stderr: &Path) -> String {
    format!(
        "--- {} ---\n{}\n--- {} ---\n{}",
        stderr.display(),
        read(stderr),
        daemon.log_file().display(),
        read(&daemon.log_file()),
    )
}

/// The pid of the namespace's daemon, once it has published a REST port.
/// `launcher` is the process that starts it: the daemon itself, or a command
/// that auto-starts it and may exit first.
fn ready_daemon_pid(daemon: &PrivateDaemon, launcher: &mut Child, stderr: &Path) -> u32 {
    let deadline = Instant::now() + READY_WITHIN;
    let mut launcher_exited: Option<Instant> = None;
    loop {
        if let Ok(Some(record)) = read_pid_file_opt(&daemon.pid_file()) {
            if record.rest.is_some() {
                return record.pid;
            }
        }
        if launcher_exited.is_none() && matches!(launcher.try_wait(), Ok(Some(_))) {
            launcher_exited = Some(Instant::now());
        }
        if let Some(exited) = launcher_exited {
            assert!(
                exited.elapsed() < Duration::from_secs(15),
                "the launcher exited and no daemon became ready\n{}",
                evidence(daemon, stderr)
            );
        }
        assert!(
            Instant::now() < deadline,
            "no daemon became ready within {READY_WITHIN:?}\n{}",
            evidence(daemon, stderr)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The command line of `pid`, as `ps` reports it.
fn command_line(pid: u32) -> String {
    let output = Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .reliable_output()
        .expect("run ps");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// An `ah` command that starts the daemon on demand runs the hidden
/// `ah daemon serve --daemon-child`, and neither the daemon's log (which also
/// receives its stderr) nor the command's own stderr carries the deprecation
/// banner (AD-AREQ7).
///
/// @spec specs/CLI/server.md#planned-changes
/// @spec specs/Auto-Daemonization.md#on-demand-spawn
#[test]
fn an_on_demand_spawn_runs_daemon_serve_and_writes_no_deprecation_banner() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let stderr = root.path().join("status.stderr");
    let mut status = ah_in(&daemon)
        .args(["credentials", "status"])
        .stderr(std::fs::File::create(&stderr).expect("create the stderr log"))
        .spawn()
        .expect("spawn ah credentials status");

    let pid = ready_daemon_pid(&daemon, &mut status, &stderr);
    let argv = command_line(pid);
    let _ = status.wait();
    let (launcher_stderr, log) = (read(&stderr), read(&daemon.log_file()));
    daemon.stop();

    assert!(
        argv.contains(" daemon serve --daemon-child"),
        "the on-demand spawn runs `ah daemon serve --daemon-child`: {argv}\n{}",
        evidence(&daemon, &stderr)
    );
    assert!(
        !log.is_empty(),
        "the spawned daemon writes its log at {}",
        daemon.log_file().display()
    );
    assert!(
        !log.contains(BANNER) && !launcher_stderr.contains(BANNER),
        "an on-demand spawn writes no deprecation banner\n{}",
        evidence(&daemon, &stderr)
    );
}

/// The banner is still written for a person who runs `ah daemon serve`
/// without `--daemon-child`: the control for the test above, which shows its
/// absence there is the flag's doing.
///
/// @spec specs/CLI/server.md#planned-changes
#[test]
fn a_person_who_runs_daemon_serve_is_told_it_is_deprecated() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let stderr = root.path().join("serve.stderr");
    let mut serve = ah_in(&daemon)
        .args(["daemon", "serve"])
        .stderr(std::fs::File::create(&stderr).expect("create the stderr log"))
        // Detached, so the namespace's stop reaches it as it reaches a spawn.
        .process_group(0)
        .spawn()
        .expect("spawn ah daemon serve");

    ready_daemon_pid(&daemon, &mut serve, &stderr);
    let banner = read(&stderr);
    daemon.stop();
    let _ = serve.kill();
    let _ = serve.wait();

    assert!(
        banner.contains(BANNER),
        "`ah daemon serve` run by a person prints the deprecation banner\n{}",
        evidence(&daemon, &stderr)
    );
}
