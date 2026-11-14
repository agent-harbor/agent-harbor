// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! The daemon survives a low inherited open-file limit
//! (`specs/Auto-Daemonization.md` § "Descriptor limit at startup").
//!
//! After a home-switch on macOS the fleet's daemon was started with a soft
//! `RLIMIT_NOFILE` of 256. It held 234 descriptors five seconds later (45 on
//! `daemon.sqlite`, 44 on its WAL, 15 sockets, 15 kqueues), then stopped
//! accepting IPC connections with `Too many open files (os error 24)` and could
//! not write its own log.
//!
//! The daemon here is the real one, started the way every command starts it
//! but from a shell that has run `ulimit -S -n 256`, so it inherits exactly the
//! limit that crashed the fleet. The cases check what the daemon did about it
//! (`/proc/<pid>/limits`, the log line with both values) and then what matters:
//! that it still serves, with more control-socket connections open at once than
//! the inherited limit allows, and still performs a viewer's forwarded queue
//! write while it holds them.
//!
//! The macOS ceiling (`OPEN_MAX`, 10240) is not exercised here: this test runs
//! on Linux only.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use ah_core::control_plane_wire::{ControlRequest, ControlResponse};
use ah_notification_routing::{AgentEventQueue, EventKind, EventSeverity, NewEvent};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_daemon.rs"]
mod private_daemon;

const SUITE: &str = "daemon-low-open-file-limit";

/// The soft limit the daemon is started under: the macOS default that crashed
/// the fleet.
const INHERITED_SOFT_LIMIT: u64 = 256;

/// More simultaneous control-socket connections than the inherited limit
/// allows descriptors for, so that a daemon still at 256 cannot serve them all.
const CONCURRENT_CONNECTIONS: usize = 300;

/// `(soft, hard)` of "Max open files" in `/proc/<pid>/limits`, `None` for
/// "unlimited".
fn open_file_limits(pid: u32) -> (Option<u64>, Option<u64>) {
    let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).expect("read limits");
    let line = limits
        .lines()
        .find(|line| line.starts_with("Max open files"))
        .expect("a Max open files line");
    let mut fields = line.split_whitespace().skip(3);
    let parse = |field: Option<&str>| match field.expect("a limit field") {
        "unlimited" => None,
        number => Some(number.parse::<u64>().expect("a numeric limit")),
    };
    (parse(fields.next()), parse(fields.next()))
}

fn open_descriptors(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd")).expect("read fd dir").count()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_started_under_a_soft_limit_of_256_raises_it_and_keeps_serving() {
    let mut log = FailureLog::new(SUITE, "limit-256");
    let root = tempfile::Builder::new().prefix("nofile-").tempdir_in("/tmp").expect("root");
    let home: PathBuf = root.path().join("h");
    std::fs::create_dir_all(&home).expect("create AH_HOME");
    let database = home.join("daemon.sqlite");
    let daemon = private_daemon::PrivateDaemon::new(&home);

    // `ah session list` autospawns the daemon, which inherits this shell's
    // limit. `exec "$0"` keeps the limit and loses the shell.
    let mut start = Command::new("sh");
    start
        .arg("-c")
        .arg(format!(
            "ulimit -S -n {INHERITED_SOFT_LIMIT} && exec \"$0\" session list"
        ))
        .arg(assert_cmd::cargo::cargo_bin!("ah"))
        .current_dir(&home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.join("home"))
        .env("XDG_CONFIG_HOME", home.join("home/.config"))
        .env("XDG_STATE_HOME", home.join("home/.local/state"))
        .env("XDG_DATA_HOME", home.join("home/.local/share"))
        .env("TMPDIR", &home)
        .env("NO_COLOR", "1");
    daemon.configure(&mut start);
    let output = start.reliable_output().expect("run ah session list");
    log.output("start", &output);

    let pid_file = ah_cli::daemon::read_pid_file_opt(&daemon.pid_file())
        .expect("read the pid file")
        .unwrap_or_else(|| panic!("the daemon did not start (see {})", log.path().display()));
    let pid = pid_file.pid;

    // 1. The daemon raised the limit it was given.
    let (soft, hard) = open_file_limits(pid);
    log.note(&format!("daemon {pid}: soft={soft:?} hard={hard:?}"));
    let soft = soft.expect("the daemon's soft limit is finite after the raise");
    assert!(
        soft > INHERITED_SOFT_LIMIT,
        "the daemon runs at its inherited soft limit of {soft} (see {})",
        log.path().display()
    );
    // The platform ceiling is 2^20 on Linux (`daemon::nofile`).
    let expected = hard.map_or(1 << 20, |hard| hard.min(1 << 20));
    assert_eq!(
        soft, expected,
        "the soft limit is the hard limit, capped at the platform ceiling"
    );

    // 2. It said so in its log, with both values.
    let daemon_log = std::fs::read_to_string(daemon.log_file()).unwrap_or_default();
    assert!(
        daemon_log.contains("raised the daemon's open-file soft limit")
            && daemon_log.contains("soft_before=256"),
        "the daemon's log lacks the raise line with the inherited value: {daemon_log}"
    );

    // 3. It serves more simultaneous connections than 256 descriptors allow.
    let mut connections = Vec::new();
    for index in 0..CONCURRENT_CONNECTIONS {
        let mut stream = tokio::net::UnixStream::connect(&pid_file.control_sock)
            .await
            .unwrap_or_else(|error| panic!("connection {index}: {error}"));
        ControlRequest::Ping(index as u64)
            .write_to(&mut stream)
            .await
            .expect("send a ping");
        connections.push(stream);
    }
    for (index, stream) in connections.iter_mut().enumerate() {
        let reply =
            tokio::time::timeout(Duration::from_secs(20), ControlResponse::read_from(stream))
                .await
                .unwrap_or_else(|_| panic!("connection {index} was not answered"))
                .expect("read a pong");
        assert_eq!(reply, ControlResponse::Pong(index as u64));
    }
    let held = open_descriptors(pid);
    log.note(&format!(
        "daemon holds {held} descriptors with {CONCURRENT_CONNECTIONS} connections open"
    ));
    assert!(
        held > INHERITED_SOFT_LIMIT as usize,
        "the load was meant to need more descriptors than the inherited limit allows, got {held}"
    );

    // 4. While it holds them, it still performs a viewer's forwarded queue
    // write: the daemon opens its database (two descriptors per connection)
    // for it on the first request.
    let options = SqliteConnectOptions::from_str(&format!("sqlite:{}", database.display()))
        .expect("parse the url")
        .read_only(true)
        .pragma("query_only", "ON");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("open the read-only viewer pool");
    let forwarder = ah_cli::queue_forwarder::DaemonQueueForwarder::new(
        &database,
        daemon.pid_file(),
        Duration::from_secs(10),
    );
    let viewer = AgentEventQueue::new(pool, ah_cli::session_progress::publisher_allowlist())
        .with_forwarder(Arc::new(forwarder));
    viewer
        .append(
            "default",
            "ses_fd_limit",
            NewEvent::substrate(
                EventKind::new("session.finished").expect("kind"),
                EventSeverity::Info,
                "test",
                "published while the daemon held its connections",
            ),
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "forwarded write under load: {error} (see {})",
                log.path().display()
            )
        });

    // 5. And it is still the same process, not a restarted one.
    assert!(
        ah_cli::daemon::is_pid_alive(pid),
        "the daemon died under load"
    );
    drop(connections);
}
