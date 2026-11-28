// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A database opened with a bounded wait bounds its writes too
//! (`MigrationLockWait::AtMost`; `specs/Agent-Notification-Channel.md`
//! § "The daemon is the single writer", launch bounds).
//!
//! An agent launch opens the daemon database with a few seconds' bound and then
//! writes its session row, its status and its events through that handle. The
//! bound used to cover the open only: each later write waited the pool's full
//! 60 s `busy_timeout` behind whichever long-running viewer held the file's one
//! write lock, so a launch that "did not hang" in the open hung in the first
//! write. Here a plain connection holds the write lock the way such a viewer
//! does, and the bounded handle's write must fail inside its bound with the
//! lock named in the error.
//!
//! No fake is involved: the file is a real migrated `daemon.sqlite`-shaped
//! database and the blocker a real second connection holding `BEGIN IMMEDIATE`.

use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

use ah_local_db::{Database, MigrationLockWait, PoolConfig, is_lock_timeout_message};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, SqliteConnection};

/// The bound the launch gives its handle in the test. Short, so the test is
/// quick, but long enough that a write which waited out the 60 s default could
/// not have finished inside the assertion's window.
const BOUND: Duration = Duration::from_secs(1);

async fn blocker(path: &Path) -> SqliteConnection {
    let mut connection = SqliteConnectOptions::from_str(&format!("sqlite:{}", path.display()))
        .expect("parse the sqlite url")
        .connect()
        .await
        .expect("connect the blocking connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut connection)
        .await
        .expect("take the write lock");
    connection
}

async fn busy_timeout_ms(db: &Database) -> i64 {
    sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(db.pool())
        .await
        .expect("read the busy timeout")
}

#[tokio::test]
async fn a_bounded_open_bounds_the_writes_made_through_it() {
    let directory = tempfile::tempdir().expect("create the test directory");
    let path = directory.path().join("daemon.sqlite");

    // A migrated file with a table to write, as the daemon leaves it.
    let migrated = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("migrate the database");
    assert_eq!(
        busy_timeout_ms(&migrated).await,
        60_000,
        "the default is unchanged"
    );
    sqlx::query("CREATE TABLE launch_write_probe (value TEXT)")
        .execute(migrated.pool())
        .await
        .expect("create the probe table");
    drop(migrated);

    let launch = Database::open_sqlite_path_with_migration_lock_wait(
        &path,
        &PoolConfig::default(),
        MigrationLockWait::AtMost(BOUND),
    )
    .await
    .expect("a current database opens inside the bound");
    assert_eq!(
        busy_timeout_ms(&launch).await,
        1_000,
        "the launch's pool waits on a lock only as long as the launch's bound"
    );

    // A long-running viewer: it holds the write lock for far longer than the
    // test waits.
    let mut holder = blocker(&path).await;

    let started = Instant::now();
    let outcome = sqlx::query("INSERT INTO launch_write_probe (value) VALUES ('launch')")
        .execute(launch.pool())
        .await;
    let waited = started.elapsed();

    let error = outcome.expect_err("the write cannot proceed while the lock is held");
    let message = format!("{error:#}");
    assert!(
        is_lock_timeout_message(&message),
        "the failure must name the lock, got: {message}"
    );
    assert!(
        waited < BOUND * 5,
        "the write waited {waited:?}; the bound is {BOUND:?} and the default is 60 s"
    );

    // Released, the same handle writes again: the bound is a wait limit, not a
    // poisoned pool.
    sqlx::query("ROLLBACK").execute(&mut holder).await.expect("release the lock");
    holder.close().await.expect("close the blocking connection");
    sqlx::query("INSERT INTO launch_write_probe (value) VALUES ('launch')")
        .execute(launch.pool())
        .await
        .expect("the write succeeds once the lock is free");
}

#[test]
fn lock_timeouts_are_recognised_by_their_sqlite_wording() {
    assert!(is_lock_timeout_message(
        "error returned from database: (code: 5) database is locked"
    ));
    assert!(is_lock_timeout_message(
        "error returned from database: (code: 6) database table is locked"
    ));
    assert!(!is_lock_timeout_message("no such table: sessions"));
}
