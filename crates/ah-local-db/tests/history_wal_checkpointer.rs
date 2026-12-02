// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 0.6.18 HF-history-wal: `history.sqlite` has its own WAL checkpointer, as
//! `daemon.sqlite` has (`Database::spawn_wal_checkpointer`, HF10).
//!
//! Production's `history.sqlite-wal` reached 1.44 GiB with the main file not
//! checkpointed for a day (lane2, 2026-12-02 05:21Z): the history store's pool
//! ran only SQLite's auto-checkpoint, inside commits, and nothing ever reset
//! the log. Here a keyed history store on a real file commits a few MB of
//! WAL. Its checkpointer copies the log back and RESETS it to zero bytes
//! (`TRUNCATE`), and the main file takes the pages.
//!
//! Revert check: the checkpointer does nothing (`spawn_wal_checkpointer_with`
//! spawns an empty task), and the WAL keeps its size.
//!
//! CRITICAL SAFETY: an invented fixture in a temporary directory; the key is
//! a fixed test constant.

use std::time::{Duration, Instant};

use ah_local_db::history::Fts5HistoryStore;
use ah_vault_crypto::SymmetricKey;

const KEY: [u8; 32] = [0x7b; 32];

fn size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map_or(0, |metadata| metadata.len())
}

/// @tag hub-perf
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_history_wal_is_checkpointed_and_reset() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("history.sqlite");
    let wal = dir.path().join("history.sqlite-wal");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open history.sqlite");
    // A few MB committed in one transaction: below the auto-checkpoint's
    // 4000 pages, so only the checkpointer moves them.
    sqlx::query("CREATE TABLE IF NOT EXISTS hf_history_wal (x BLOB)")
        .execute(store.pool())
        .await
        .expect("create");
    let mut tx = store.pool().begin().await.expect("begin");
    for _ in 0..3_000 {
        sqlx::query("INSERT INTO hf_history_wal (x) VALUES (randomblob(2048))")
            .execute(&mut *tx)
            .await
            .expect("insert");
    }
    tx.commit().await.expect("commit");
    let before = size(&wal);
    assert!(before > 4 << 20, "the commit is in the WAL: {before} bytes");
    let main_before = size(&path);

    let policy = ah_local_db::wal_reset::ResetPolicy {
        threshold: 1 << 20,
        every: Duration::from_secs(60),
        backoff_start: Duration::from_millis(100),
        attempts: std::sync::Arc::default(),
    };
    let task = store.spawn_wal_checkpointer_with(Duration::from_millis(50), Some(policy));
    let deadline = Instant::now() + Duration::from_secs(10);
    while size(&wal) != 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let after = size(&wal);
    task.abort();
    assert_eq!(
        after, 0,
        "the history WAL is reset to zero by its checkpointer ({before} bytes before)"
    );
    assert!(
        size(&path) > main_before,
        "the main file took the WAL's pages: {main_before} -> {}",
        size(&path)
    );
}

/// 0.6.18 HF-history-wal, the pinned-reader case (hub-perf-lead): while a
/// read transaction holds its snapshot in `history.sqlite`'s WAL, the
/// checkpointer's `TRUNCATE` reset cannot restart the log. It returns busy
/// within its short timeout and backs off, and production's gauge shows the
/// WAL kept, not a false reset. Once the reader ends, the next due reset
/// restarts the log at zero bytes.
///
/// The test also states the cost of an IDLE passive checkpoint (a WAL with
/// nothing to copy), the checkpointer's steady state on a quiet history.
/// SQLite then reads only the wal-index header in the `-shm`, whatever the
/// size of the main file. The time per call goes to the test log.
///
/// @tag hub-perf
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_reader_keeps_the_history_wal_until_it_ends() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("history.sqlite");
    let wal = dir.path().join("history.sqlite-wal");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open history.sqlite");
    sqlx::query("CREATE TABLE IF NOT EXISTS hf_history_wal (x BLOB)")
        .execute(store.pool())
        .await
        .expect("create");
    let mut tx = store.pool().begin().await.expect("begin");
    for _ in 0..1_500 {
        sqlx::query("INSERT INTO hf_history_wal (x) VALUES (randomblob(2048))")
            .execute(&mut *tx)
            .await
            .expect("insert");
    }
    tx.commit().await.expect("commit");
    // A reader holds its snapshot: a read inside an open transaction.
    let mut reader = store.pool().begin().await.expect("a reader");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hf_history_wal")
        .fetch_one(&mut *reader)
        .await
        .expect("read");
    assert_eq!(rows, 1_500);
    let held = size(&wal);
    assert!(held > 1 << 20, "the WAL holds the commit: {held} bytes");

    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let policy = ah_local_db::wal_reset::ResetPolicy {
        threshold: 1 << 20,
        every: Duration::from_secs(60),
        backoff_start: Duration::from_millis(100),
        attempts: std::sync::Arc::clone(&attempts),
    };
    let task = store.spawn_wal_checkpointer_with(Duration::from_millis(50), Some(policy));
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let tried = attempts.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        tried >= 1,
        "a reset was attempted while the reader held the WAL"
    );
    assert!(
        size(&wal) > 0,
        "the reader's snapshot keeps the WAL: no reset can restart it (tried {tried})"
    );

    // The reader ends; the next due reset restarts the log.
    reader.rollback().await.expect("end the reader");
    let deadline = Instant::now() + Duration::from_secs(10);
    while size(&wal) != 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    task.abort();
    assert_eq!(
        size(&wal),
        0,
        "once the reader ended, the reset restarted the WAL"
    );

    // The idle checkpoint's cost: nothing to copy.
    const IDLE: u32 = 200;
    let started = Instant::now();
    for _ in 0..IDLE {
        ah_local_db::wal_reset::checkpoint(store.pool(), "PASSIVE")
            .await
            .expect("an idle passive checkpoint");
    }
    let per_call = started.elapsed() / IDLE;
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        format!("idle passive checkpoint on history.sqlite: {per_call:?} per call\n").as_bytes(),
    );
}

/// Peak `history.sqlite-wal` size while readers overlap without a gap and a
/// writer commits row by row, with the history checkpointer resetting at
/// `reset_threshold` bytes (`None`: no checkpointer, SQLite's auto-checkpoint
/// alone, as production's history pool ran before HF-history-wal).
async fn history_wal_under_overlapping_readers(reset_threshold: Option<u64>) -> u64 {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    const WRITES: usize = 1_200;
    const ROW_BYTES: usize = 16 * 1024;
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("history.sqlite");
    let wal = dir.path().join("history.sqlite-wal");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open history.sqlite");
    sqlx::query("CREATE TABLE hf_history_load (id INTEGER PRIMARY KEY, body BLOB NOT NULL)")
        .execute(store.pool())
        .await
        .expect("table");
    let checkpointer = reset_threshold.map(|threshold| {
        store.spawn_wal_checkpointer_with(
            Duration::from_millis(100),
            // The reset alone, on every tick (the backoff has its own tests).
            Some(ah_local_db::wal_reset::ResetPolicy {
                threshold,
                backoff_start: Duration::ZERO,
                ..ah_local_db::wal_reset::ResetPolicy::production()
            }),
        )
    });
    let stop = Arc::new(AtomicBool::new(false));
    let spawner = {
        let (pool, stop) = (store.pool().clone(), Arc::clone(&stop));
        tokio::spawn(async move {
            let mut reads = tokio::task::JoinSet::new();
            let mut every = tokio::time::interval(Duration::from_millis(3));
            while !stop.load(Ordering::Relaxed) {
                every.tick().await;
                let pool = pool.clone();
                reads.spawn(async move {
                    let mut conn = pool.acquire().await.expect("read connection");
                    sqlx::query("BEGIN").execute(&mut *conn).await.expect("begin");
                    sqlx::query("SELECT count(*) FROM hf_history_load")
                        .fetch_one(&mut *conn)
                        .await
                        .expect("read");
                    tokio::time::sleep(Duration::from_millis(8)).await;
                    sqlx::query("COMMIT").execute(&mut *conn).await.expect("commit");
                });
                while reads.try_join_next().is_some() {}
            }
            while reads.join_next().await.is_some() {}
        })
    };
    // The reads overlap before the first write.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let body = vec![7_u8; ROW_BYTES];
    let mut largest = 0;
    for _ in 0..WRITES {
        sqlx::query("INSERT INTO hf_history_load (body) VALUES (?)")
            .bind(&body)
            .execute(store.pool())
            .await
            .expect("write");
        largest = largest.max(size(&wal));
    }
    stop.store(true, Ordering::Relaxed);
    spawner.await.expect("readers");
    if let Some(checkpointer) = checkpointer {
        checkpointer.abort();
    }
    largest
}

/// 0.6.18 HF-history-wal, production's case (hub-perf-lead's /proc/locks,
/// 2026-12-02 06:00Z: all four read-mark slots of one -shm held in every
/// sample, no checkpoint lock): readers that overlap without a gap keep every
/// read-mark slot locked, a new reader shares a slot at an old frame, and a
/// passive checkpoint can never pass it. The WAL grows with every write. The
/// history checkpointer's TRUNCATE reset holds the slots while it waits for
/// the reads in flight, so the chain breaks and the WAL stays bounded, as
/// HF10 did for daemon.sqlite (`wal_reset`).
///
/// @tag hub-perf
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_readers_cannot_grow_the_history_wal_past_its_resets() {
    let written = (1_200 * 16 * 1024) as u64;
    let bounded = history_wal_under_overlapping_readers(Some(2 << 20)).await;
    assert!(
        bounded <= written / 2,
        "the history WAL stays bounded with resets: {bounded} of {written} bytes written"
    );
    let grown = history_wal_under_overlapping_readers(None).await;
    assert!(
        grown >= written * 3 / 4,
        "without the checkpointer the history WAL grows with the writes: {grown} of {written} bytes"
    );
}
