// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! The daemon is the single writer of the agent notification channel
//! (`specs/Agent-Notification-Channel.md` § "The daemon is the single writer").
//!
//! Each case runs the **real daemon** (`ah`'s own, started the way every
//! command starts it, in a namespace of the test's own: `common/private_daemon.rs`)
//! and a viewer in this process that talks to it over the real control socket.
//! The viewer's queue is built over a SQLite pool that **cannot write**
//! (`mode=ro`, `query_only`), so a publish that succeeds proves the viewer never
//! held a write transaction: the file would have refused it.
//!
//! Nothing is faked. The only thing the cases arrange is contention, with plain
//! second connections holding `BEGIN IMMEDIATE` on the daemon's file, which is
//! what a long-running `ah` process of an older build does.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cli::queue_forwarder::DaemonQueueForwarder;
use ah_cli::session_progress::publisher_allowlist;
use ah_notification_routing::{
    AgentEventQueue, EventKind, EventSeverity, NewEvent, QueueError, RefusalKind,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{ConnectOptions, SqliteConnection};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_daemon.rs"]
mod private_daemon;

const SUITE: &str = "daemon-single-writer";
const ORG: &str = "default";
const SESSION: &str = "ses_single_writer";

/// An isolated `AH_HOME`, short enough for the daemon's control socket.
struct Namespace {
    _root: TempDir,
    home: PathBuf,
    database: PathBuf,
    daemon: private_daemon::PrivateDaemon,
}

impl Namespace {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("dsw-").tempdir_in("/tmp").expect("namespace");
        let home = root.path().join("h");
        std::fs::create_dir_all(&home).expect("create AH_HOME");
        let database = home.join("daemon.sqlite");
        let daemon = private_daemon::PrivateDaemon::new(&home);
        Self {
            _root: root,
            home,
            database,
            daemon,
        }
    }

    /// `ah session list`, which starts this namespace's daemon and migrates its
    /// database, as every observer command does.
    fn start_daemon(&self, log: &mut FailureLog) {
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        command
            .args(["session", "list"])
            .current_dir(&self.home)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.home.join("home"))
            .env("XDG_CONFIG_HOME", self.home.join("home/.config"))
            .env("XDG_STATE_HOME", self.home.join("home/.local/state"))
            .env("XDG_DATA_HOME", self.home.join("home/.local/share"))
            .env("TMPDIR", &self.home)
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1");
        self.daemon.configure(&mut command);
        let output = command.reliable_output().expect("run ah session list");
        log.output("start-daemon", &output);
        assert!(
            self.daemon.pid_file().exists() && self.database.exists(),
            "the daemon did not start (see {})",
            log.path().display()
        );
    }

    /// The viewer: a queue whose pool cannot write, forwarding to this
    /// namespace's daemon.
    async fn viewer(&self, deadline: Duration) -> AgentEventQueue {
        let options =
            SqliteConnectOptions::from_str(&format!("sqlite:{}", self.database.display()))
                .expect("parse the url")
                .read_only(true)
                .pragma("query_only", "ON");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("open the read-only viewer pool");
        let forwarder = DaemonQueueForwarder::new(&self.database, self.daemon.pid_file(), deadline);
        AgentEventQueue::new(pool, publisher_allowlist()).with_forwarder(Arc::new(forwarder))
    }
}

fn finished(summary: &str) -> NewEvent {
    NewEvent::substrate(
        EventKind::new("session.finished").expect("kind"),
        EventSeverity::Info,
        "test",
        summary,
    )
}

/// A connection that holds the daemon database's write lock, as a long-running
/// viewer of an older build does.
async fn hold_write_lock(database: &Path) -> SqliteConnection {
    let mut connection = SqliteConnectOptions::from_str(&format!("sqlite:{}", database.display()))
        .expect("parse the url")
        .connect()
        .await
        .expect("connect the blocker");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut connection)
        .await
        .expect("take the write lock");
    connection
}

/// The viewer's append, supersede and retract are performed by the daemon.
#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_that_cannot_write_publishes_through_the_running_daemon() {
    let mut log = FailureLog::new(SUITE, "viewer-publishes");
    let namespace = Namespace::new();
    namespace.start_daemon(&mut log);
    let viewer = namespace.viewer(Duration::from_secs(10)).await;

    let first = viewer
        .append(
            ORG,
            SESSION,
            finished("first").with_correlation_id("standing"),
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "append through the daemon: {error} (see {})",
                log.path().display()
            )
        });
    let replaced = viewer
        .supersede(
            ORG,
            SESSION,
            first.id,
            finished("second").with_correlation_id("standing"),
        )
        .await
        .expect("supersede through the daemon");
    viewer
        .retract(ORG, SESSION, replaced.replacement.id)
        .await
        .expect("retract through the daemon");

    let read = viewer.read_from(ORG, SESSION, 0).await.expect("read back");
    assert!(
        read.iter().any(|event| event.supersedes == Some(replaced.replacement.id)),
        "the retraction the daemon wrote is readable: {read:?}"
    );
}

/// A viewer pinned to a build that predates the forwarding writes the file
/// itself; the daemon and it write one WAL file side by side.
#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_viewer_that_writes_directly_is_tolerated() {
    let mut log = FailureLog::new(SUITE, "pinned-viewer");
    let namespace = Namespace::new();
    namespace.start_daemon(&mut log);

    // The old viewer: no forwarder, a writable pool.
    let url = format!("sqlite:{}", namespace.database.display());
    let store = ah_notification_routing::NotificationStore::open_at_url(&url)
        .await
        .expect("open the store as a pinned viewer does");
    let pinned = AgentEventQueue::new(store.pool().clone(), publisher_allowlist());
    let current = namespace.viewer(Duration::from_secs(10)).await;

    let mut ids = Vec::new();
    for round in 0..3 {
        ids.push(
            pinned
                .append(
                    ORG,
                    SESSION,
                    finished(&format!("pinned {round}")).with_correlation_id(format!("p{round}")),
                )
                .await
                .expect("pinned append")
                .id,
        );
        ids.push(
            current
                .append(
                    ORG,
                    SESSION,
                    finished(&format!("current {round}")).with_correlation_id(format!("c{round}")),
                )
                .await
                .expect("forwarded append")
                .id,
        );
    }
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        6,
        "six distinct, monotonic ids from the two kinds of writer: {ids:?}"
    );
}

/// The daemon's database is locked by someone else's long transaction: the
/// forwarded write ends inside the viewer's deadline, with the daemon and its
/// lock named, instead of waiting out the lock.
#[tokio::test(flavor = "multi_thread")]
async fn a_forwarded_write_behind_a_held_lock_ends_with_a_named_cause() {
    let mut log = FailureLog::new(SUITE, "held-lock");
    let namespace = Namespace::new();
    namespace.start_daemon(&mut log);
    let deadline = Duration::from_secs(2);
    let viewer = namespace.viewer(deadline).await;

    let mut blocker = hold_write_lock(&namespace.database).await;
    let started = Instant::now();
    let outcome = viewer.append(ORG, SESSION, finished("behind the lock")).await;
    let waited = started.elapsed();
    sqlx::query("ROLLBACK").execute(&mut blocker).await.expect("release");

    let error = outcome.expect_err("the daemon cannot write while the lock is held");
    log.note(&format!("waited {waited:?}: {error}"));
    match &error {
        QueueError::Daemon {
            kind: RefusalKind::Failed,
            message,
        } => assert!(
            message.contains("daemon.sqlite"),
            "the cause names the database: {message}"
        ),
        other => panic!("expected the daemon's named failure, got {other:?}"),
    }
    assert!(
        waited < deadline + Duration::from_secs(3),
        "the viewer waited {waited:?} for a {deadline:?} deadline"
    );

    // Nothing was written behind the failure, and the lock being free again,
    // the next publish goes through.
    let later = viewer.append(ORG, SESSION, finished("after the lock")).await;
    assert!(later.is_ok(), "{later:?}");
}

/// No daemon is running: the viewer writes the file itself, as it always did.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_daemon_the_viewer_writes_directly() {
    let namespace = Namespace::new();
    let url = format!("sqlite:{}", namespace.database.display());
    let store = ah_notification_routing::NotificationStore::open_at_url(&url)
        .await
        .expect("create and migrate the file");
    // The namespace has no pid file, so there is no daemon to forward to.
    let forwarder = DaemonQueueForwarder::new(
        &namespace.database,
        namespace.daemon.pid_file(),
        Duration::from_secs(1),
    );
    let queue = AgentEventQueue::new(store.pool().clone(), publisher_allowlist())
        .with_forwarder(Arc::new(forwarder));
    let stored = queue.append(ORG, SESSION, finished("direct")).await.expect("direct append");
    assert_eq!(stored.id, 1);
}

/// A drain the daemon cannot finish inside its budget is rolled back with its
/// cursor, so the viewer, told it failed, loses nothing.
///
/// The lock is held for 4.5 s: past the daemon's write budget (4 s,
/// `DAEMON_WRITE_BUDGET`) but inside its pool's 5 s busy timeout, and inside the
/// viewer's own deadline. A daemon that kept waiting on the lock would take it
/// the moment it frees and commit the drain, consuming the events; the budget
/// makes it give up first. The same events must still be waiting afterwards.
///
/// Fails if the daemon's executor stops bounding a write by its budget (the
/// drain then succeeds at 4.5 s instead of being refused).
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_the_daemon_gave_up_on_behind_a_held_lock_leaves_its_events_for_the_next_drain() {
    let mut log = FailureLog::new(SUITE, "drain-rolled-back");
    let namespace = Namespace::new();
    namespace.start_daemon(&mut log);
    // Longer than the lock is held, so the daemon is the one to give up.
    let viewer = namespace.viewer(Duration::from_secs(15)).await;
    for round in 0..2 {
        viewer
            .append(
                ORG,
                SESSION,
                finished(&format!("e{round}")).with_correlation_id(format!("c{round}")),
            )
            .await
            .expect("seed");
    }

    let mut blocker = hold_write_lock(&namespace.database).await;
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(4500)).await;
        sqlx::query("ROLLBACK").execute(&mut blocker).await.expect("release");
    });
    let outcome = viewer.drain_for_reader(ORG, SESSION, "native-hook", 10).await;
    release.await.expect("the lock is released");
    match outcome {
        Err(QueueError::Daemon {
            kind: RefusalKind::Failed,
            message,
        }) => {
            log.note(&message);
            assert!(message.contains("rolled back"), "{message}");
        }
        other => panic!("expected the daemon's named failure, got {other:?}"),
    }

    let drained = viewer
        .drain_for_reader(ORG, SESSION, "native-hook", 10)
        .await
        .expect("the next drain succeeds");
    assert_eq!(
        drained.events.len(),
        2,
        "the failed drain consumed nothing: {drained:?}"
    );
}
