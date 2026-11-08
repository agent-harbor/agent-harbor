// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Opening the notification store over the daemon's database while another
//! connection holds its write lock (`specs/Agent-Notification-Channel.md`
//! § "Opening the queue does not take the daemon's write lock").
//!
//! Every `ah` launch and every viewer opens this store on the daemon's own
//! `daemon.sqlite`. The daemon writes that file constantly, so the write lock is
//! usually held by someone else. An open of a store that is already at the
//! current schema has no reason to need that lock, and must not wait for it:
//! a launch that waits here waits for the daemon's writer, and the agent does
//! not start.
//!
//! The blocker is a plain `BEGIN IMMEDIATE` on a table the daemon owns, so what
//! is contended is the file's write lock and nothing the store itself writes.
//! The lock is held for longer than the test waits, so an open that waits for
//! it cannot finish before the release.

use ah_notification_routing::NotificationStore;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Executor, SqlitePool};
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

/// A per-test log file, so a failure leaves a full record outside the test
/// output (`AGENTS.md` § Test writing guidelines).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-notification-routing-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write the test log");
    }
}

/// A pool on the same file the way the daemon opens it: WAL persisted in the
/// header, several connections, and a busy handler.
async fn daemon_style_pool(url: &str) -> SqlitePool {
    let options = SqliteConnectOptions::from_str(url)
        .expect("parse the sqlite url")
        .busy_timeout(Duration::from_secs(60));
    SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("open the daemon-style pool")
}

/// The store's own open, over a database at the current schema, while another
/// connection holds the write lock, must return without waiting for the lock.
#[tokio::test]
async fn opening_a_current_store_takes_no_write_lock() {
    let mut log = TestLog::new("open-current-store-under-write-lock");
    let temp = tempfile::tempdir().expect("create the test tempdir");
    let path = temp.path().join("daemon.sqlite");
    let url = format!("sqlite:{}", path.display());

    // First open migrates the file; the store is then current.
    NotificationStore::open_at_url(&url).await.expect("migrate the store once");
    let pool = daemon_style_pool(&url).await;
    pool.execute("CREATE TABLE daemon_owned (id INTEGER PRIMARY KEY, value TEXT)")
        .await
        .expect("create a table standing in for the daemon's own");

    // The daemon: a writer holding the write lock across the moment a launch
    // opens the store.
    let mut blocker = pool.acquire().await.expect("acquire the blocking connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .expect("take the SQLite write lock");
    sqlx::query("INSERT INTO daemon_owned (value) VALUES ('in flight')")
        .execute(&mut *blocker)
        .await
        .expect("stage the daemon's write");
    log.record("the write lock is held by an uncommitted daemon write");

    let producer = tokio::spawn(async move { NotificationStore::open_at_url(&url).await });

    // The open must finish while the lock is still held. Give it a second:
    // long enough for a busy handler to be entered, far short of the hold.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let finished_while_locked = producer.is_finished();
    log.record(format!(
        "open finished while the write lock was held: {finished_while_locked}"
    ));

    sqlx::query("COMMIT")
        .execute(&mut *blocker)
        .await
        .expect("release the write lock");
    drop(blocker);

    let opened = producer.await.expect("the open task panicked");
    if let Err(error) = &opened {
        log.record(format!("open_at_url failed: {error:#}"));
    }
    opened.expect("opening a current store must succeed");
    assert!(
        finished_while_locked,
        "opening a store already at the current schema waited for the daemon's write lock; \
         see {}",
        log.path.display()
    );
    log.record("a current store opened without the write lock");
}
