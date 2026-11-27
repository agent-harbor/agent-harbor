// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RA-M1b slice 1 (`milestones/2026-11-25-Single-Instance-Work.milestones.org`):
//! a process that hands its queue writes to the daemon must not hold the
//! daemon's database open. [`NotificationStore::lazy_at_url`] builds a store
//! that opens nothing and migrates nothing; [`NotificationStore::prepare`] is
//! what a caller that must write the file itself runs first.
//!
//! @tag notifications
//! @tag integration
//! @spec specs/Auto-Daemonization.md

#[cfg(target_os = "linux")]
use std::path::Path;

use ah_notification_routing::NotificationStore;

/// The descriptors this process holds on `database` or its `-wal` / `-shm`
/// companions, read from `/proc/self/fd`.
#[cfg(target_os = "linux")]
fn descriptors_on(database: &Path) -> Vec<String> {
    let prefix = database.to_string_lossy().into_owned();
    std::fs::read_dir("/proc/self/fd")
        .expect("read /proc/self/fd")
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .map(|target| target.to_string_lossy().into_owned())
        .filter(|target| target.starts_with(&prefix))
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_lazy_store_holds_no_descriptor_until_it_is_prepared() {
    let dir = tempfile::tempdir().expect("temp dir");
    let database = dir.path().join("daemon.sqlite");
    // `attach` requires the file to exist: a producer never creates it.
    std::fs::write(&database, b"").expect("create the database file");
    let url = format!("sqlite:{}", database.display());

    let store = NotificationStore::lazy_at_url(&url).expect("a lazy store");
    assert!(
        descriptors_on(&database).is_empty(),
        "a lazy store must not open the file: {:?}",
        descriptors_on(&database)
    );
    assert_eq!(
        std::fs::metadata(&database).expect("stat").len(),
        0,
        "a lazy store must not write the file"
    );

    store.prepare().await.expect("prepare migrates the file");
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'agent_session_events'",
    )
    .fetch_one(store.pool())
    .await
    .expect("read the schema");
    assert_eq!(
        tables, 1,
        "prepare must leave the notification schema in the file"
    );
    // Idempotent: a second prepare finds nothing to do.
    store.prepare().await.expect("a second prepare");
}

/// A direct use of the lazy store (a read, or a write the daemon did not
/// perform) finds the schema: the file is prepared the first time anything
/// connects to it. A queue read such as `find_live_correlated` goes straight
/// to the pool, so preparing only before forwarded writes would leave it
/// reading an unmigrated file.
#[tokio::test]
async fn a_lazy_store_prepares_the_file_on_its_first_direct_use() {
    let dir = tempfile::tempdir().expect("temp dir");
    let database = dir.path().join("daemon.sqlite");
    std::fs::write(&database, b"").expect("create the database file");
    let url = format!("sqlite:{}", database.display());

    let store = NotificationStore::lazy_at_url(&url).expect("a lazy store");
    // No `prepare()`: the first query is what must find the table.
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_session_events")
        .fetch_one(store.pool())
        .await
        .expect("a direct read finds the notification schema");
    assert_eq!(events, 0);
}
