// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The database's spend-admission locks (`ah_local_db::SpendAdmissionLock`,
//! `specs/Task-Orchestration-SDK.md` § "Spend budget"), on a real PostgreSQL
//! cluster and a real SQLite file.
//!
//! * Two database handles, each with a pool of its own as two server processes
//!   have, exclude each other on a task's lock and on an organization's lock,
//!   and a holder's drop releases the lock to the waiter.
//! * Holders parked on their locks leave the pool room for their own reads:
//!   more concurrent admissions in distinct organizations than the pool has
//!   connections all complete, each reading through the pool while it holds
//!   its lock.
//! * On SQLite the lock holds nothing.
//!
//! # Mocks
//!
//! None. PostgreSQL is mandatory (`DATABASE_URL`, provided by the ephemeral
//! cluster of `scripts/with-ephemeral-postgres.sh`): its absence fails the
//! test rather than skipping it. Every run uses fresh organization and task
//! ids, so tests sharing the cluster never contend on one another's keys.

use std::time::Duration;

use ah_local_db::{Database, PoolConfig, PostgresConfig, SpendAdmissionLock, SslMode};

/// A handle on the ephemeral cluster's database with a pool of
/// `max_connections` connections, failing an acquisition after
/// `acquire_timeout_secs`.
async fn open_postgres(max_connections: u32, acquire_timeout_secs: u64) -> Database {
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
            max_connections,
            connect_timeout: acquire_timeout_secs,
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

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

/// Whether `take` is still waiting after `wait`.
async fn still_waiting<F: std::future::Future>(
    take: &mut std::pin::Pin<Box<F>>,
    wait: Duration,
) -> bool {
    tokio::time::timeout(wait, take.as_mut()).await.is_err()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_admission_locks_exclude_across_database_handles_until_dropped() {
    let one = open_postgres(4, 10).await;
    let other = open_postgres(4, 10).await;
    let org = fresh("org");
    let task = fresh("task");

    // The task's lock: a second handle's admission into the same task waits
    // while the first holds it, and gets it once the first drops it.
    let held = SpendAdmissionLock::take(&one, &org, Some(&task)).await.expect("take");
    assert!(held.holds_database_lock());
    let mut waiter = Box::pin(SpendAdmissionLock::take(&other, &org, Some(&task)));
    assert!(
        still_waiting(&mut waiter, Duration::from_millis(500)).await,
        "an admission into the same task through another handle waits while the lock is held"
    );
    drop(held);
    let second = tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("the waiter takes the lock once the holder drops it")
        .expect("take");

    // The organization's lock: a Manager turn (organization only) through the
    // first handle waits while an admission into one of the organization's
    // tasks holds it through the other.
    let mut turn = Box::pin(SpendAdmissionLock::take(&one, &org, None));
    assert!(
        still_waiting(&mut turn, Duration::from_millis(500)).await,
        "the organization's lock excludes a turn while a task admission of the organization holds it"
    );
    drop(second);
    let turn = tokio::time::timeout(Duration::from_secs(10), turn)
        .await
        .expect("the turn takes the organization's lock once it is released")
        .expect("take");

    // Control: another organization's admission does not wait.
    let elsewhere = tokio::time::timeout(
        Duration::from_secs(10),
        SpendAdmissionLock::take(&other, &fresh("org"), Some(&task)),
    )
    .await
    .expect("another organization's lock is free")
    .expect("take");
    drop(elsewhere);
    drop(turn);
}

/// More concurrent admissions in distinct organizations than the pool has
/// connections, each reading through the pool while it holds its lock, all
/// complete. Were every connection parked on a locking transaction, each
/// holder would wait for a connection for its read until the acquire timeout
/// failed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_admission_lock_holders_leave_the_pool_room_for_their_reads() {
    const POOL: u32 = 2;
    const ADMISSIONS: usize = 4;
    let db = std::sync::Arc::new(open_postgres(POOL, 5).await);
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(ADMISSIONS));
    let admissions: Vec<_> = (0..ADMISSIONS)
        .map(|_| {
            let db = std::sync::Arc::clone(&db);
            let barrier = std::sync::Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                let lock = SpendAdmissionLock::take(&db, &fresh("org"), Some(&fresh("task")))
                    .await
                    .map_err(|error| format!("take: {error}"))?;
                // The admission's own read, on another connection of the pool,
                // while the lock is held.
                sqlx::query("SELECT pg_catalog.pg_sleep(0.2)")
                    .execute(db.pool())
                    .await
                    .map_err(|error| format!("the holder's read: {error}"))?;
                drop(lock);
                Ok::<(), String>(())
            })
        })
        .collect();
    let mut failures = Vec::new();
    for admission in admissions {
        if let Err(error) = tokio::time::timeout(Duration::from_secs(60), admission)
            .await
            .expect("an admission finishes")
            .expect("admission task")
        {
            failures.push(error);
        }
    }
    assert!(
        failures.is_empty(),
        "{ADMISSIONS} admissions over a pool of {POOL} connections all complete: {failures:?}"
    );
}

#[tokio::test]
async fn test_admission_lock_holds_nothing_on_sqlite() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = Database::open_sqlite_path(&dir.path().join("hub.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    let lock = SpendAdmissionLock::take(&db, "org", Some("task")).await.expect("take");
    assert!(!lock.holds_database_lock());
    // Nothing is held, so a second take does not wait.
    let again = tokio::time::timeout(
        Duration::from_secs(5),
        SpendAdmissionLock::take(&db, "org", Some("task")),
    )
    .await
    .expect("a SQLite take never waits")
    .expect("take");
    drop((lock, again));
}
