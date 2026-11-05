// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local task manager's workspace-removal obligations
//! (`session_workspace_cleanups`, `specs/FS-Snapshots/Git-Based-Snapshots.md`
//! § Cleanup, "Task session worktrees").
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh session
//! ids, so tests sharing the cluster's database never see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::Path;

use ah_local_db::{
    Database, NewSessionWorkspaceCleanup, PoolConfig, PostgresConfig, SessionWorkspaceCleanupStore,
    SslMode,
};
use test_log::TestLog;

fn session_id() -> String {
    format!("session-{}", uuid::Uuid::new_v4().simple())
}

async fn open_sqlite(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

/// Record, read back, replace, list and discharge: the write-ahead lifecycle of
/// one obligation, and the independence of two sessions' records.
async fn lifecycle(log: &mut TestLog, db: &Database) {
    let store = SessionWorkspaceCleanupStore::new(db.pool());
    let first = session_id();
    let second = session_id();
    let worktree = Path::new("/scratch/cache/ah/git-worktrees/ah_1_2_0_main");

    assert_eq!(
        store.get(&first).await.unwrap(),
        None,
        "nothing recorded yet"
    );
    assert!(
        !store.remove(&first).await.unwrap(),
        "discharging an unrecorded obligation reports that nothing was recorded"
    );

    store
        .record(NewSessionWorkspaceCleanup {
            session_id: &first,
            provider: "git",
            working_copy: "worktree",
            cleanup_token: "git:worktree:ah_1_2_0:main",
            exec_path: worktree,
        })
        .await
        .unwrap();
    let recorded = store.get(&first).await.unwrap().expect("the obligation is recorded");
    log.record(format!("recorded: {recorded:?}"));
    assert_eq!(recorded.session_id, first);
    assert_eq!(recorded.provider, "git");
    assert_eq!(recorded.working_copy, "worktree");
    assert_eq!(recorded.cleanup_token, "git:worktree:ah_1_2_0:main");
    assert_eq!(recorded.exec_path, worktree);
    assert!(
        !recorded.recorded_at.is_empty(),
        "the record carries database time"
    );

    // A second preparation of the same session (the first workspace was rolled
    // back) replaces the record rather than failing on the primary key.
    let replacement = Path::new("/scratch/cache/ah/git-worktrees/ah_1_3_0_main");
    store
        .record(NewSessionWorkspaceCleanup {
            session_id: &first,
            provider: "git",
            working_copy: "worktree",
            cleanup_token: "git:worktree:ah_1_3_0:main",
            exec_path: replacement,
        })
        .await
        .unwrap();
    let replaced = store.get(&first).await.unwrap().expect("still recorded");
    assert_eq!(replaced.cleanup_token, "git:worktree:ah_1_3_0:main");
    assert_eq!(replaced.exec_path, replacement);

    store
        .record(NewSessionWorkspaceCleanup {
            session_id: &second,
            provider: "git",
            working_copy: "worktree",
            cleanup_token: "git:branch:ah_4_5_0:task-7",
            exec_path: Path::new("/scratch/cache/ah/git-worktrees/ah_4_5_0_task-7"),
        })
        .await
        .unwrap();
    // Both records were written within the same database second, so their
    // relative order is not observable; what is, is that both are listed.
    let mut listed: Vec<String> = store
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|cleanup| cleanup.session_id)
        .filter(|id| *id == first || *id == second)
        .collect();
    log.record(format!("listed: {listed:?}"));
    listed.sort();
    let mut expected = vec![first.clone(), second.clone()];
    expected.sort();
    assert_eq!(
        listed, expected,
        "listing returns every recorded obligation"
    );

    assert!(
        store.remove(&first).await.unwrap(),
        "the first obligation is discharged"
    );
    assert_eq!(store.get(&first).await.unwrap(), None);
    assert!(
        store.get(&second).await.unwrap().is_some(),
        "discharging one session's obligation leaves another's in place"
    );
    assert!(store.remove(&second).await.unwrap());
    assert!(
        !store.remove(&second).await.unwrap(),
        "discharging twice is harmless and reports the second as a no-op"
    );
}

#[tokio::test]
async fn sqlite_lifecycle() {
    let mut log = TestLog::new("session-workspace-cleanups-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let db = open_sqlite(&dir.path().join("local.sqlite")).await;
    lifecycle(&mut log, &db).await;
}

#[tokio::test]
async fn postgres_lifecycle() {
    let mut log = TestLog::new("session-workspace-cleanups-postgres");
    let db = open_postgres().await;
    lifecycle(&mut log, &db).await;
}
