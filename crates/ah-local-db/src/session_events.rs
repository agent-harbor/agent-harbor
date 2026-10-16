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

use std::collections::{BTreeSet, HashMap};

use sqlx::{Any, AnyPool, Row, Transaction};

use crate::db_time::{conn_is_postgres, db_now};
use crate::dialect::{portable, portable_conn};
use crate::session_fence::{EffectKind, FenceDecision, SessionEpoch, SessionEpochStore};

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
    /// The signed tenant transaction of a tenant-scoped store could not be
    /// opened.
    #[error("persistence error: {0}")]
    Persistence(#[from] crate::Error),
}

/// Result alias.
pub type SessionEventResult<T> = std::result::Result<T, SessionEventError>;

/// Durable session-event log + per-consumer cursor over `session_events` /
/// `session_event_cursors`.
///
/// A store made with [`SessionEventStore::for_database`] runs every
/// [`append`](SessionEventStore::append) in the organization's signed tenant
/// transaction. Hosted request traffic needs that: the workspace feed's
/// session producer runs inside the append and reads the session's row, which
/// forced row-level security shows only to its own signed organization.
pub struct SessionEventStore<'a> {
    pool: &'a AnyPool,
    tenant: Option<(&'a crate::Database, String)>,
}

impl<'a> SessionEventStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool, tenant: None }
    }

    /// A store whose appends run in `org_id`'s signed tenant transaction
    /// (`Database::begin_tenant_tx`). On SQLite without an org-context
    /// provider that is a plain transaction, so local behaviour is unchanged.
    pub fn for_database(database: &'a crate::Database, org_id: &str) -> Self {
        Self {
            pool: database.pool(),
            tenant: Some((database, org_id.to_string())),
        }
    }

    /// Open the transaction one append runs in: signed for the store's
    /// organization when it has one, plain otherwise.
    async fn begin(&self) -> SessionEventResult<Transaction<'a, Any>> {
        match &self.tenant {
            Some((database, org_id)) => Ok(database.begin_tenant_tx(org_id).await?),
            None => Ok(self.pool.begin().await?),
        }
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
            let mut tx = self.begin().await?;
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
                    // The workspace feed's session producer (EP17) records a
                    // lifecycle event in the same transaction.
                    crate::workspace_feed::mirror_session_event(
                        &mut tx, session_id, next, kind, payload, &now,
                    )
                    .await?;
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
        let mut tx = self.begin().await?;
        let next: i64 = sqlx::query(&next_sql)
            .bind(session_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get("next")?;
        sqlx::query(&insert_sql)
            .bind(session_id)
            .bind(next)
            .bind(kind)
            .bind(payload)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        crate::workspace_feed::mirror_session_event(&mut tx, session_id, next, kind, payload, &now)
            .await?;
        tx.commit().await?;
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
                    // The workspace feed's session producer (EP17).
                    crate::workspace_feed::mirror_session_event(
                        &mut tx, session_id, next, kind, payload, &now,
                    )
                    .await?;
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

    /// **§8.2 session-epoch-fenced authoritative append
    /// (Task-Resource-Management M11).**
    ///
    /// This is the production authoritative-sink chokepoint for a session's
    /// *durable outputs* — the [`EffectKind::ResultPublish`] /
    /// [`EffectKind::DurableSessionOutput`] category of §8.2. It admits the effect
    /// against the DURABLE per-session execution epoch
    /// ([`SessionEpochStore::admit`]) and appends the event **only if the effect's
    /// epoch is still current for the session**. A fenced (stale-epoch) instance —
    /// e.g. a partitioned zombie that restart already bumped past — is a *harmless
    /// no-op* at this sink: `Ok(None)` is returned and NOTHING is written.
    ///
    /// Returns:
    /// - `Ok(Some(seq))` — admitted (the effect's epoch is `>=` the session's
    ///   high-water mark); the event was appended at the returned monotonic
    ///   per-session `seq`.
    /// - `Ok(None)` — **fenced**: the effect carries an epoch *below* the highest
    ///   granted for the session (a stale instance); nothing was appended.
    ///
    /// Atomicity: the epoch high-water mark only ever *increases* (bump is the
    /// sole authority, [`SessionEpochStore::bump`]) and [`admit`] is compare-only,
    /// so the read-then-append pair is race-free with respect to the property that
    /// matters here — a stale effect (`effect_epoch < highest`) can never be
    /// admitted by a concurrent bump (a bump only raises `highest`, keeping the
    /// stale effect rejected), and a *current* effect that races a concurrent
    /// restart bump is the legitimate pre-restart instance's in-flight write, which
    /// §8.2 admits. See [`SessionEpochStore::admit`].
    ///
    /// [`admit`]: SessionEpochStore::admit
    pub async fn append_session_fenced(
        &self,
        epochs: &SessionEpochStore<'_>,
        session_id: &str,
        effect_epoch: SessionEpoch,
        _kind: EffectKind,
        event_kind: &str,
        payload: Option<&str>,
    ) -> SessionEventResult<Option<i64>> {
        // Admit against the durable per-session execution epoch. `_kind` is the
        // §8.2 effect classification recorded by the caller; `admit` is
        // kind-agnostic (every authoritative effect is fenced identically).
        let decision = epochs.admit(session_id, effect_epoch).await.map_err(|e| match e {
            crate::session_fence::SessionEpochStoreError::Db(db) => SessionEventError::Db(db),
        })?;
        match decision {
            FenceDecision::RejectedStale { .. } => Ok(None),
            FenceDecision::Admitted { .. } => {
                let seq = self.append(session_id, event_kind, payload).await?;
                Ok(Some(seq))
            }
        }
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

    /// Read complete durable streams for many sessions without an N+1 query.
    ///
    /// IDs are chunked only to respect backend bind limits; every chunk is
    /// ordered by session and sequence so callers can merge each stream with
    /// in-memory or AHR sources deterministically.
    pub async fn read_all_for_sessions(
        &self,
        session_ids: &[String],
    ) -> SessionEventResult<HashMap<String, Vec<SessionEvent>>> {
        const CHUNK_SIZE: usize = 500;
        // Deduplicate before chunking. Besides avoiding redundant binds, this
        // prevents the same stream from being appended twice when duplicate
        // IDs fall into different chunks.
        let unique_session_ids = session_ids.iter().collect::<BTreeSet<_>>();
        let unique_session_ids = unique_session_ids.into_iter().collect::<Vec<_>>();
        let mut grouped = HashMap::new();
        for chunk in unique_session_ids.chunks(CHUNK_SIZE) {
            if chunk.is_empty() {
                continue;
            }
            let mut sql = String::from(
                "SELECT session_id, seq, kind, payload, created_at FROM session_events WHERE session_id IN (",
            );
            for index in 0..chunk.len() {
                if index > 0 {
                    sql.push_str(", ");
                }
                sql.push('?');
            }
            sql.push_str(") ORDER BY session_id ASC, seq ASC");
            let sql = portable(self.pool, &sql).await?;
            let mut query = sqlx::query(&sql);
            for session_id in chunk {
                query = query.bind(*session_id);
            }
            for row in query.fetch_all(self.pool).await? {
                let event = SessionEvent {
                    session_id: row.try_get("session_id")?,
                    seq: row.try_get("seq")?,
                    kind: row.try_get("kind")?,
                    payload: row.try_get("payload")?,
                    created_at: row.try_get("created_at")?,
                };
                grouped.entry(event.session_id.clone()).or_insert_with(Vec::new).push(event);
            }
        }
        Ok(grouped)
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

    #[tokio::test]
    async fn append_session_fenced_rejects_stale_epoch_and_admits_current() {
        use crate::session_fence::{EffectKind, SessionEpoch};
        let db = Database::open_in_memory().await.unwrap();
        let events = SessionEventStore::new(db.pool());
        let epochs = SessionEpochStore::new(db.pool());

        // Fresh session runs at INITIAL: the current instance's output is admitted.
        let seq0 = events
            .append_session_fenced(
                &epochs,
                "sess-fence",
                SessionEpoch::INITIAL,
                EffectKind::DurableSessionOutput,
                "result",
                Some(r#"{"n":0}"#),
            )
            .await
            .unwrap();
        assert_eq!(
            seq0,
            Some(1),
            "the current-epoch output is admitted + appended"
        );

        // Restart bumps the durable epoch to 1.
        let e1 = epochs.bump("sess-fence").await.unwrap();
        assert_eq!(e1, SessionEpoch::new(1));

        // The partitioned zombie tries to publish at its stale epoch 0 → fenced,
        // nothing appended (a harmless no-op at the live sink).
        let stale = events
            .append_session_fenced(
                &epochs,
                "sess-fence",
                SessionEpoch::INITIAL,
                EffectKind::ResultPublish,
                "result",
                Some(r#"{"zombie":true}"#),
            )
            .await
            .unwrap();
        assert_eq!(
            stale, None,
            "the stale-epoch effect must be rejected (no-op)"
        );

        // The replacement publishes at the bumped epoch 1 → admitted.
        let seq1 = events
            .append_session_fenced(
                &epochs,
                "sess-fence",
                e1,
                EffectKind::ResultPublish,
                "result",
                Some(r#"{"n":1}"#),
            )
            .await
            .unwrap();
        assert_eq!(seq1, Some(2));

        // The durable log contains exactly the two admitted events — never the
        // zombie's.
        let all = events.read_after("sess-fence", 0).await.unwrap();
        assert_eq!(all.len(), 2);
        assert!(!all.iter().any(|e| e.payload.as_deref() == Some(r#"{"zombie":true}"#)));
    }
}
