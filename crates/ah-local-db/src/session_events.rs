// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable session-event cursor — Durable-Execution-State-and-HA M5 (§4).
//!
//! Correctness must NOT depend on sticky load-balancer sessions: an
//! SSE/WebSocket consumer reconnecting to **any replica** resumes from a
//! **durable event cursor** with no gap or duplication. This store backs that
//! cursor over the shared DB:
//!
//! - [`SessionEventStore::append`] assigns a monotonic per-session `seq` (the
//!   resumable cursor position) and records the event durably. Any replica
//!   appends to the same shared table.
//! - [`SessionEventStore::read_after`] returns the events with `seq` strictly
//!   greater than the consumer's last-seen cursor — exactly the gap-free,
//!   duplicate-free resume an SSE `Last-Event-ID` reconnect needs, served by
//!   ANY replica off the shared DB.
//! - [`SessionEventStore::ack_cursor`] persists a consumer's durable cursor so a
//!   reconnect that does not carry `Last-Event-ID` still resumes correctly.
//!
//! Stickiness remains a valid LB optimization, but the cursor — not stickiness —
//! is the reliability mechanism.

use sqlx::{AnyPool, Row};

use crate::db_time::{conn_is_postgres, db_now};
use crate::dialect::{portable, portable_conn};

/// A durable session event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEvent {
    pub session_id: String,
    /// Monotonic per-session sequence — the resumable cursor position.
    pub seq: i64,
    pub kind: String,
    pub payload: Option<String>,
    pub created_at: String,
}

/// Errors specific to the session-event store.
#[derive(Debug, thiserror::Error)]
pub enum SessionEventError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Result alias.
pub type SessionEventResult<T> = std::result::Result<T, SessionEventError>;

/// Durable session-event log + per-consumer cursor over `session_events` /
/// `session_event_cursors`.
pub struct SessionEventStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SessionEventStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Append an event, assigning the next monotonic per-session `seq`. Returns
    /// the assigned `seq`. Any replica may call this; the `seq` is allocated
    /// inside a transaction so concurrent appends from different replicas do not
    /// collide (the `(session_id, seq)` PK rejects a duplicate and the loser
    /// retries).
    pub async fn append(
        &self,
        session_id: &str,
        kind: &str,
        payload: Option<&str>,
    ) -> SessionEventResult<i64> {
        let now = db_now(self.pool).await?;
        // Build dialect-portable query strings once (the backend cannot change
        // mid-call). Both the seq-allocation SELECT and the INSERT carry `?`
        // placeholders that PostgreSQL needs rewritten to `$n`.
        let next_sql = portable(
            self.pool,
            "SELECT COALESCE(MAX(seq), 0) + 1 AS next FROM session_events WHERE session_id = ?",
        )
        .await?;
        let insert_sql = portable(
            self.pool,
            r#"
                INSERT INTO session_events (session_id, seq, kind, payload, created_at)
                VALUES (?, ?, ?, ?, ?)
                "#,
        )
        .await?;
        // Bounded retry on a PK collision (two replicas racing the same next seq).
        for _ in 0..16 {
            let mut tx = self.pool.begin().await?;
            let next: i64 = sqlx::query(&next_sql)
                .bind(session_id)
                .fetch_one(&mut *tx)
                .await?
                .try_get("next")?;

            let res = sqlx::query(&insert_sql)
                .bind(session_id)
                .bind(next)
                .bind(kind)
                .bind(payload)
                .bind(&now)
                .execute(&mut *tx)
                .await;

            match res {
                Ok(_) => {
                    tx.commit().await?;
                    return Ok(next);
                }
                Err(_) => {
                    // PK collision (raced) — roll back and retry with a fresh max.
                    let _ = tx.rollback().await;
                    continue;
                }
            }
        }
        // Final attempt surfaces the real error.
        let next: i64 = sqlx::query(&next_sql)
            .bind(session_id)
            .fetch_one(self.pool)
            .await?
            .try_get("next")?;
        sqlx::query(&insert_sql)
            .bind(session_id)
            .bind(next)
            .bind(kind)
            .bind(payload)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(next)
    }

    /// **Atomic epoch-fenced append (M11, §4 "no double write across cutover").**
    ///
    /// Append an event guarded by the shard epoch in a SINGLE transaction, so the
    /// fence (read of `shards.epoch` for `(cell_id, shard_id)`) and the durable
    /// append commit together. This closes the read-then-append TOCTOU that let a
    /// dead owner at epoch `e` and a fresh peer at `e+1` BOTH append across an
    /// actor cutover: the epoch read and the insert can no longer be split by a
    /// concurrent `ShardStore::claim` epoch bump.
    ///
    /// Returns:
    /// - `Ok(Some(seq))` — the shard is at `expected_epoch` (or has no `shards`
    ///   row — the unfenced single-node case, exactly as the M4 operations worker
    ///   treats it); the event was appended at the returned monotonic per-session
    ///   `seq`.
    /// - `Ok(None)` — **fenced**: a `shards` row exists and its live epoch is not
    ///   `expected_epoch`, so the caller no longer owns the shard; NOTHING was
    ///   appended. The caller surfaces this as `Fenced`.
    ///
    /// On PostgreSQL the in-tx `SELECT … FOR UPDATE` on the `shards` row makes a
    /// concurrent claim's epoch-bump `UPDATE` serialize against this append, so
    /// the two cannot interleave. On SQLite the single-writer serialization gives
    /// the same atomicity without the row lock.
    pub async fn append_fenced(
        &self,
        cell_id: &str,
        shard_id: &str,
        expected_epoch: i64,
        session_id: &str,
        kind: &str,
        payload: Option<&str>,
    ) -> SessionEventResult<Option<i64>> {
        let now = db_now(self.pool).await?;
        // Bounded retry on a PK collision (two replicas racing the same next seq),
        // mirroring `append`. Each attempt is ONE atomic fence+append tx. The
        // final attempt (`last`) propagates the real insert error instead of
        // swallowing it as a retry.
        const ATTEMPTS: usize = 16;
        for attempt in 0..ATTEMPTS {
            let last = attempt + 1 == ATTEMPTS;
            let mut tx = self.pool.begin().await?;
            let is_pg = conn_is_postgres(&mut tx);

            // Fence: read the live shard epoch in-tx. On PG, lock the row so a
            // concurrent claim's epoch bump serializes against this append.
            let epoch_sql = portable_conn(
                &mut tx,
                if is_pg {
                    "SELECT epoch FROM shards WHERE cell_id = ? AND shard_id = ? FOR UPDATE"
                } else {
                    "SELECT epoch FROM shards WHERE cell_id = ? AND shard_id = ?"
                },
            );
            let shard_row = sqlx::query(&epoch_sql)
                .bind(cell_id)
                .bind(shard_id)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(row) = &shard_row {
                let current: i64 = row.try_get("epoch")?;
                if current != expected_epoch {
                    // Fenced: a peer owns the shard at a different epoch. Nothing
                    // is appended.
                    let _ = tx.rollback().await;
                    return Ok(None);
                }
            }
            // Current epoch, or no shard row (unfenced single-node): append.
            let next_sql = portable_conn(
                &mut tx,
                "SELECT COALESCE(MAX(seq), 0) + 1 AS next FROM session_events WHERE session_id = ?",
            );
            let next: i64 = sqlx::query(&next_sql)
                .bind(session_id)
                .fetch_one(&mut *tx)
                .await?
                .try_get("next")?;
            let insert_sql = portable_conn(
                &mut tx,
                r#"
                INSERT INTO session_events (session_id, seq, kind, payload, created_at)
                VALUES (?, ?, ?, ?, ?)
                "#,
            );
            let res = sqlx::query(&insert_sql)
                .bind(session_id)
                .bind(next)
                .bind(kind)
                .bind(payload)
                .bind(&now)
                .execute(&mut *tx)
                .await;
            match res {
                Ok(_) => {
                    tx.commit().await?;
                    return Ok(Some(next));
                }
                Err(e) => {
                    // PK collision (raced) — roll back and retry with a fresh max,
                    // unless this was the final attempt, in which case surface the
                    // real error.
                    let _ = tx.rollback().await;
                    if last {
                        return Err(SessionEventError::Db(e));
                    }
                    continue;
                }
            }
        }
        // The loop above always returns within ATTEMPTS iterations (the final
        // attempt either commits or propagates the error), so this is
        // unreachable; keep the function total without an `unwrap`.
        unreachable!("append_fenced retry loop always returns within ATTEMPTS")
    }

    /// **Resume from a durable cursor (§4).** Return every event for the session
    /// with `seq > after_seq`, in order — exactly the gap-free, duplicate-free
    /// tail an SSE/WebSocket reconnect resumes from. `after_seq = 0` returns the
    /// whole stream. Served by any replica off the shared DB.
    pub async fn read_after(
        &self,
        session_id: &str,
        after_seq: i64,
    ) -> SessionEventResult<Vec<SessionEvent>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT session_id, seq, kind, payload, created_at
              FROM session_events
             WHERE session_id = ? AND seq > ?
             ORDER BY seq ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(session_id).bind(after_seq).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(SessionEvent {
                    session_id: row.try_get("session_id")?,
                    seq: row.try_get("seq")?,
                    kind: row.try_get("kind")?,
                    payload: row.try_get("payload")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Persist a consumer's durable cursor (the highest `seq` it has consumed)
    /// so a reconnect that does not carry `Last-Event-ID` still resumes from the
    /// right place on any replica. Monotonic: never lowers an existing cursor.
    pub async fn ack_cursor(
        &self,
        session_id: &str,
        consumer_id: &str,
        acked_seq: i64,
    ) -> SessionEventResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO session_event_cursors (session_id, consumer_id, acked_seq, updated_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(session_id, consumer_id) DO UPDATE SET
                acked_seq = CASE
                    WHEN excluded.acked_seq > session_event_cursors.acked_seq
                    THEN excluded.acked_seq
                    ELSE session_event_cursors.acked_seq
                END,
                updated_at = excluded.updated_at
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(session_id)
            .bind(consumer_id)
            .bind(acked_seq)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Read a consumer's durable cursor (0 when it has never acked).
    pub async fn cursor_of(&self, session_id: &str, consumer_id: &str) -> SessionEventResult<i64> {
        let sql = portable(
            self.pool,
            "SELECT acked_seq FROM session_event_cursors WHERE session_id = ? AND consumer_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(consumer_id)
            .fetch_optional(self.pool)
            .await?;
        Ok(row.map(|r| r.try_get::<i64, _>("acked_seq")).transpose()?.unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn append_assigns_monotonic_seq_and_resume_is_gapfree() {
        let db = Database::open_in_memory().await.unwrap();
        let store = SessionEventStore::new(db.pool());
        assert_eq!(store.append("s1", "started", None).await.unwrap(), 1);
        assert_eq!(
            store.append("s1", "progress", Some(r#"{"p":1}"#)).await.unwrap(),
            2
        );
        assert_eq!(
            store.append("s1", "progress", Some(r#"{"p":2}"#)).await.unwrap(),
            3
        );

        // A consumer that saw up to seq 1 resumes from 2 with no gap/dup.
        let tail = store.read_after("s1", 1).await.unwrap();
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].seq, 2);
        assert_eq!(tail[1].seq, 3);

        // Durable cursor persists the consumer position.
        store.ack_cursor("s1", "consumer-a", 2).await.unwrap();
        assert_eq!(store.cursor_of("s1", "consumer-a").await.unwrap(), 2);
        // Monotonic: a lower ack does not lower it.
        store.ack_cursor("s1", "consumer-a", 1).await.unwrap();
        assert_eq!(store.cursor_of("s1", "consumer-a").await.unwrap(), 2);
    }
}
