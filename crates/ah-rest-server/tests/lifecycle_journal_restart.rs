// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! `hub_restart_does_not_force_a_full_resync` (Hub Hot-Path Performance
//! HHP-M3, audit row L9;
//! `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`): a daemon
//! following the session lifecycle feed reconnects after a hub restart with
//! its cursor and receives only the records it missed, without paging
//! `GET /api/v1/sessions`.
//!
//! A server with two running sessions is followed by a daemon to the
//! journal's head. The server stops; while it is down, one session is marked
//! `interrupted` in its row (as a start-up settles a session whose recorder
//! is gone, outside the journal). The server starts again over the same
//! database. The daemon's cursor is still a position in the journal (no
//! resync), and replaying from it gives exactly the interruption. A cursor
//! from before the restart that names a lost position resyncs.
//!
//! # Mocks
//!
//! None: the production state builder (`DefaultServerDependencies`) over a
//! real SQLite database, twice, and the production journal subscription the
//! feed endpoint serves.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ah_rest_api_contract::{SessionLifecycleKind, SessionStatus};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::session_lifecycle::SubscriptionStart;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-lifecycle-journal-restart");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn config(dir: &std::path::Path) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        ..ServerConfig::default()
    }
}

#[tokio::test]
async fn hub_restart_does_not_force_a_full_resync() {
    let mut log = TestLog::new("hub_restart_does_not_force_a_full_resync");
    let dir = tempfile::tempdir().expect("temp dir");
    let journal_file =
        ah_rest_server::session_lifecycle_persist::journal_path(&config(dir.path()).database_path)
            .expect("a file database");

    // The server before the restart: two running sessions, a daemon caught up.
    let (epoch, cursor, interrupted, kept) = {
        // A server that runs (a read-only replay writes no journal).
        let (state, aborts) = DefaultServerDependencies::new(config(dir.path()))
            .await
            .expect("server state")
            .into_state_with_abort_handles();
        let journal = state.session_store.session_lifecycle().expect("a lifecycle feed");
        // Running sessions whose rows a launch wrote, published to the feed
        // as the store publishes a write. (Not launched here: the executor
        // of this server would run a queued session.)
        let mut ids = Vec::new();
        for n in 0..2 {
            let id = format!("restart-session-{n}");
            ah_local_db::test_insert_minimal_session_row(
                state.db.pool(),
                &id,
                ah_local_db::DEFAULT_TENANT_ID,
            )
            .await
            .expect("a running session row");
            let session =
                state.session_store.get_session(&id).await.expect("read").expect("the session");
            assert_eq!(session.session.status, SessionStatus::Running);
            journal.session_created(&session.session, Some(None));
            ids.push(id);
        }
        let head = journal.head();
        let cursor = journal.cursor(head);
        log.line(format!(
            "before the restart: head {head}, daemon cursor {cursor}"
        ));
        // The journal is persisted within a second of changing.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let persisted = ah_rest_server::session_lifecycle_persist::read(&journal_file)
                .expect("read the journal file");
            if persisted.as_ref().is_some_and(|snapshot| snapshot.head == head) {
                break;
            }
            assert!(Instant::now() < deadline, "the journal is persisted");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let epoch = journal.epoch().to_string();
        for abort in aborts {
            abort.abort();
        }
        (epoch, cursor, ids[0].clone(), ids[1].clone())
    };

    // While the server is down, a session is settled in its row directly.
    {
        let db = ah_local_db::Database::open_sqlite_path(
            &dir.path().join("rest.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("open the database");
        let updated = sqlx::query(
            "UPDATE sessions SET status = 'interrupted', \
             ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?",
        )
        .bind(&interrupted)
        .execute(db.pool())
        .await
        .expect("settle a session");
        assert_eq!(updated.rows_affected(), 1);
        db.pool().close().await;
    }

    // The restart.
    let (state, aborts) = DefaultServerDependencies::new(config(dir.path()))
        .await
        .expect("server state")
        .into_state_with_abort_handles();
    let journal = state.session_store.session_lifecycle().expect("a lifecycle feed");
    log.line(format!(
        "after the restart: epoch {}, head {}",
        journal.epoch(),
        journal.head()
    ));
    assert_eq!(journal.epoch(), epoch, "the journal continues its epoch");

    let subscription = journal.subscribe(Some(&cursor));
    let SubscriptionStart::Replay(records) = subscription.start else {
        panic!(
            "the daemon's cursor resynced after the restart: {:?}",
            subscription.start
        );
    };
    let missed = records
        .iter()
        .map(|record| {
            (
                record.event.session_id.clone(),
                record.event.kind,
                record.event.status.clone(),
            )
        })
        .collect::<Vec<_>>();
    log.line(format!("replayed: {missed:?}"));
    assert_eq!(
        missed,
        vec![(
            interrupted.clone(),
            SessionLifecycleKind::SessionCompleted,
            SessionStatus::Interrupted
        )],
        "only the change the daemon missed: the session settled while the server was down"
    );
    assert!(
        !missed.iter().any(|(id, ..)| id == &kept),
        "the unchanged session is not repeated"
    );

    // A position the previous process may have numbered after it persisted
    // cannot be trusted: it resyncs.
    let seq = cursor.rsplit_once('-').expect("cursor").1.parse::<u64>().expect("seq");
    let lost = format!("{epoch}-{}", seq + 1);
    assert!(
        matches!(
            journal.subscribe(Some(&lost)).start,
            SubscriptionStart::Resync(_)
        ),
        "a lost position resyncs"
    );
    for abort in aborts {
        abort.abort();
    }
}
