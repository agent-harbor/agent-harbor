// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeping a busy SQLite file database's WAL bounded (0.6.18 HF10).
//!
//! A `PASSIVE` checkpoint (and SQLite's auto-checkpoint, also passive) copies
//! the WAL's frames back into the database but cannot *reset* the log while
//! any reader is in it. On a hub whose short reads overlap without a gap, the
//! writer never finds a moment with no reader, so the log never restarts at
//! frame 0 and every commit appends: production's `daemon.sqlite-wal` grew by
//! ~6.8 MB/min with every checkpoint complete (`busy|log|checkpointed` =
//! `0|26999|26531`, 2026-12-01), because nothing ever ran a checkpoint that
//! resets the log.
//!
//! [`reset`] runs `wal_checkpoint(TRUNCATE)` under a short busy timeout
//! ([`RESET_BUSY_TIMEOUT_MS`]). A `TRUNCATE` (like `RESTART`) holds the
//! writer lock while it waits, so no new frames arrive, and a reader that
//! begins after the log is fully copied back reads the database file (read
//! mark 0) and does not hold the reset back: only the reads already in flight
//! must finish, and short reads do within the timeout. When they do not, the
//! checkpoint returns busy and the next period tries again.
//!
//! No reader gate: a gate that holds back new acquisitions during the reset
//! was tried and its revert check did not fail (the reset alone succeeds
//! under continuously overlapping short reads). A gate comes back only with a
//! test that shows the reset starving without it.

use std::time::Duration;

/// The reset's busy timeout: how long its `TRUNCATE` waits for the readers
/// already in flight to leave the WAL.
pub const RESET_BUSY_TIMEOUT_MS: u64 = 50;

/// The WAL size at which the checkpointer resets the log. With a checkpoint
/// every few seconds this keeps the WAL under 64 MiB (also the
/// `journal_size_limit`).
pub const RESET_THRESHOLD_BYTES: u64 = 32 << 20;

/// A reset at least this often while the WAL holds anything, so a slowly
/// growing log is truncated too.
pub const RESET_EVERY: Duration = Duration::from_secs(10 * 60);

/// The row of `PRAGMA wal_checkpoint(...)`: whether it was blocked (`busy`),
/// the WAL's frames (`log`) and how many of them are in the database
/// (`checkpointed`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckpointRow {
    pub busy: i64,
    pub log: i64,
    pub checkpointed: i64,
}

impl CheckpointRow {
    /// A `TRUNCATE`/`RESTART` that reset the log.
    pub fn reset(&self) -> bool {
        self.busy == 0
    }
}

/// Run `PRAGMA wal_checkpoint(mode)` on `executor` and read its row.
pub async fn checkpoint<'e, E>(executor: E, mode: &str) -> Result<CheckpointRow, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Any>,
{
    use sqlx::Row;
    let row = sqlx::query(&format!("PRAGMA wal_checkpoint({mode})"))
        .fetch_one(executor)
        .await?;
    Ok(CheckpointRow {
        busy: row.try_get(0)?,
        log: row.try_get(1)?,
        checkpointed: row.try_get(2)?,
    })
}

/// Reset `pool`'s WAL: `wal_checkpoint(TRUNCATE)` under a
/// [`RESET_BUSY_TIMEOUT_MS`] busy timeout, on a connection that gets its own
/// busy timeout back after (or leaves the pool).
pub async fn reset(pool: &sqlx::AnyPool) -> Result<CheckpointRow, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let previous: i64 = sqlx::query_scalar("PRAGMA busy_timeout").fetch_one(&mut *conn).await?;
    sqlx::query(&format!("PRAGMA busy_timeout = {RESET_BUSY_TIMEOUT_MS}"))
        .execute(&mut *conn)
        .await?;
    let row = checkpoint(&mut *conn, "TRUNCATE").await;
    if sqlx::query(&format!("PRAGMA busy_timeout = {previous}"))
        .execute(&mut *conn)
        .await
        .is_err()
    {
        // Never back in the pool with the reset's short timeout.
        drop(conn.detach());
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Rows the writer appends ([`wal_under_overlapping_readers`]), 16 KiB
    /// each: ~19 MiB in all.
    const WRITES: usize = 1_200;
    const ROW_BYTES: usize = 16 * 1024;

    /// The largest the WAL got while reads overlap WITHOUT A GAP and a writer appends
    /// [`WRITES`] rows, with a checkpoint every 100 ms that resets the log
    /// past `reset_threshold` (or never, with `None`). A new read starts every
    /// 3 ms and holds its transaction for 8 ms, so about three are always in
    /// flight and no instant is free of readers: the shape of production's
    /// overlapping short reads (agent-upgrades'
    /// caution, 2026-12-01).
    async fn wal_under_overlapping_readers(reset_threshold: Option<u64>) -> u64 {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wal_reset.sqlite");
        let url = format!("sqlite:{}", path.display());
        let db = crate::Database::open(&url, &crate::PoolConfig::default())
            .await
            .expect("open sqlite database");
        sqlx::query("CREATE TABLE wal_load (id INTEGER PRIMARY KEY, body BLOB NOT NULL)")
            .execute(db.pool())
            .await
            .expect("table");
        let checkpointer = db
            .spawn_wal_checkpointer_with(Duration::from_millis(100), reset_threshold)
            .expect("a file database's checkpointer");
        let stop = Arc::new(AtomicBool::new(false));
        let spawner = {
            let (pool, stop) = (db.read_pool().clone(), Arc::clone(&stop));
            tokio::spawn(async move {
                let mut reads = tokio::task::JoinSet::new();
                let mut every = tokio::time::interval(Duration::from_millis(3));
                while !stop.load(Ordering::Relaxed) {
                    every.tick().await;
                    let pool = pool.clone();
                    reads.spawn(async move {
                        let mut conn = pool.acquire().await.expect("read connection");
                        sqlx::query("BEGIN").execute(&mut *conn).await.expect("begin");
                        sqlx::query("SELECT count(*) FROM wal_load")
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
        // The reads are overlapping before the first write.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let wal = path.with_file_name("wal_reset.sqlite-wal");
        let wal_bytes = || std::fs::metadata(&wal).map_or(0, |m| m.len());
        let body = vec![7_u8; ROW_BYTES];
        let mut largest = 0;
        for _ in 0..WRITES {
            sqlx::query("INSERT INTO wal_load (body) VALUES (?)")
                .bind(&body)
                .execute(db.pool())
                .await
                .expect("write");
            largest = largest.max(wal_bytes());
        }
        stop.store(true, Ordering::Relaxed);
        spawner.await.expect("reads");
        checkpointer.abort();
        largest
    }

    /// HF10: under reads that overlap without a gap, the reset keeps the WAL
    /// bounded (at most half of what was written, with a 2 MiB threshold),
    /// where passive checkpoints alone (before HF10) let it grow with every
    /// write (at least three quarters of it). Revert check: the reset's `TRUNCATE`
    /// made `PASSIVE` (no reset), and the bound fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_reset_keeps_the_wal_bounded_under_overlapping_readers() {
        let written = (WRITES * ROW_BYTES) as u64;
        // Bounded: a small fraction of what was written. The threshold is
        // 2 MiB; the peak adds a tick's writes, and one more for each reset
        // that came back busy and retried (a fast disk writes MBs per tick).
        let bounded = wal_under_overlapping_readers(Some(2 << 20)).await;
        assert!(
            bounded <= written / 2,
            "the WAL stays bounded with resets: {bounded} of {written} bytes written"
        );
        let grown = wal_under_overlapping_readers(None).await;
        assert!(
            grown >= written * 3 / 4,
            "passive checkpoints alone let it grow with the writes: {grown} of {written} bytes"
        );
    }
}
