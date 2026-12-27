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

use ah_domain_types::{AccountLineageReplay, DurableAccountEventCodec, SessionAccountEvent};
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

/// The `kind`s (REST contract `type` tags) of the account-bearing session
/// lifecycle events [`SessionEventStore::replay_account_lineage`] folds.
///
/// This crate does not depend on the REST contract: account events are encoded
/// and decoded through a [`DurableAccountEventCodec`], whose canonical
/// implementation is `ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC`.
pub const ACCOUNT_EVENT_KINDS: &[&str] = &[
    "session_started",
    "session_resumed",
    "session_waiting_for_rate_limit_reset",
    "session_rate_limit_wait_completed",
    "session_account_switched",
];

/// [`ACCOUNT_EVENT_KINDS`] as an SQL list of literals (`'a', 'b', ...`), in
/// that order. The partial index `idx_session_events_account_kinds` (migration
/// `20261218000200_session_events_account_kinds_index`) lists exactly these
/// literals, and SQLite uses a partial index only when the query's WHERE clause
/// contains the predicate's term, so every read of account events spells the
/// kinds this way rather than binding them as parameters.
pub fn account_event_kinds_sql() -> String {
    ACCOUNT_EVENT_KINDS
        .iter()
        .map(|kind| format!("'{kind}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The statement [`SessionEventStore::read_account_events`] runs, with one `?`
/// placeholder (the session id). Public so a plan test can show it is answered
/// by `idx_session_events_account_kinds` and visits none of the session's
/// other events.
pub fn account_events_sql() -> String {
    format!(
        "SELECT session_id, seq, kind, payload, created_at \
           FROM session_events \
          WHERE session_id = ? AND kind IN ({}) \
          ORDER BY seq ASC",
        account_event_kinds_sql()
    )
}

/// A session event just inserted into `session_events`, as a
/// [`SessionEventHook`] is told of it.
#[derive(Debug, Clone, Copy)]
pub struct AppendedSessionEvent<'e> {
    pub session_id: &'e str,
    /// The `seq` the insert assigned.
    pub seq: i64,
    pub kind: &'e str,
    pub payload: Option<&'e str>,
}

/// Work that must commit atomically with every session event append
/// (the persisted wait state, milestone M1: the REST server folds the event
/// into the session's `session_wait_state` row).
///
/// This crate does not know the REST contract, so the work is passed in. It
/// runs inside the append's transaction, after the insert and before the
/// commit, on the transaction's connection: an error fails the append, which
/// is rolled back, so the event and what the hook wrote commit together or
/// not at all. It runs in [`SessionEventStore::append`],
/// [`SessionEventStore::append_fenced`] and every append of the delivery
/// journal ([`crate::SessionDeliveryStore::with_hook`]).
#[async_trait::async_trait]
pub trait SessionEventHook: Send + Sync {
    /// `event` was inserted on `conn`, whose transaction is still open.
    async fn after_append(
        &self,
        conn: &mut sqlx::AnyConnection,
        event: AppendedSessionEvent<'_>,
    ) -> crate::Result<()>;
}

/// A shared [`SessionEventHook`].
pub type SharedSessionEventHook = std::sync::Arc<dyn SessionEventHook>;

/// Run `hook`, if any, for `event` on `conn` (inside the append's
/// transaction).
pub(crate) async fn run_hook(
    hook: Option<&SharedSessionEventHook>,
    conn: &mut sqlx::AnyConnection,
    event: AppendedSessionEvent<'_>,
) -> crate::Result<()> {
    match hook {
        Some(hook) => hook.after_append(conn, event).await,
        None => Ok(()),
    }
}

/// Errors specific to the session-event store.
#[derive(Debug, thiserror::Error)]
pub enum SessionEventError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    /// A durable event payload could not be encoded or decoded.
    #[error("session event payload error: {0}")]
    Payload(#[from] serde_json::Error),
    /// The signed tenant transaction of a tenant-scoped store could not be
    /// opened.
    #[error("persistence error: {0}")]
    Persistence(#[from] crate::Error),
}

/// How many times [`SessionEventStore::append`] tries to claim the next `seq`
/// before reporting the collision. Each loss means another append of the same
/// session landed first.
const MAX_APPEND_ATTEMPTS: usize = 16;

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
    /// Run inside every append's transaction ([`SessionEventHook`]).
    hook: Option<SharedSessionEventHook>,
}

impl<'a> SessionEventStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            tenant: None,
            hook: None,
        }
    }

    /// This store, running `hook` inside every append's transaction.
    #[must_use]
    pub fn with_hook(mut self, hook: Option<SharedSessionEventHook>) -> Self {
        self.hook = hook;
        self
    }

    /// A store whose appends run in `org_id`'s signed tenant transaction
    /// (`Database::begin_tenant_tx`). On SQLite without an org-context
    /// provider that is a plain transaction, so local behaviour is unchanged.
    pub fn for_database(database: &'a crate::Database, org_id: &str) -> Self {
        Self {
            pool: database.pool(),
            tenant: Some((database, org_id.to_string())),
            hook: None,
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
    /// the assigned `seq`. Any replica may call this.
    ///
    /// The `seq` is allocated by the INSERT itself (`INSERT … SELECT
    /// MAX(seq) + 1 … RETURNING seq`), so there is no window between reading
    /// the next `seq` and claiming it. On SQLite a write statement holds the
    /// database's write lock from its start, so concurrent appends — from
    /// every replica sharing the file — serialize and never collide. On
    /// PostgreSQL two concurrent statements can still compute the same
    /// `seq`; the `(session_id, seq)` key refuses the second, which retries
    /// (bounded) against the new maximum.
    pub async fn append(
        &self,
        session_id: &str,
        kind: &str,
        payload: Option<&str>,
    ) -> SessionEventResult<i64> {
        let now = db_now(self.pool).await?;
        let insert_sql = portable(
            self.pool,
            "INSERT INTO session_events (session_id, seq, kind, payload, created_at) \
             SELECT ?, COALESCE(MAX(seq), 0) + 1, ?, ?, ? \
             FROM session_events WHERE session_id = ? \
             RETURNING seq",
        )
        .await?;
        let mut attempt = 0;
        loop {
            attempt += 1;
            // One transaction per attempt: signed for the store's organization
            // when it has one, and shared with the workspace feed's session
            // producer (EP17), which records a lifecycle event atomically with
            // the append.
            let mut tx = self.begin().await?;
            // `fetch_all`, not `fetch_one`: the statement must be stepped to
            // completion. On SQLite a write statement left after its first
            // RETURNING row would keep its write — and the write lock — open.
            let inserted = sqlx::query(&insert_sql)
                .bind(session_id)
                .bind(kind)
                .bind(payload)
                .bind(&now)
                .bind(session_id)
                .fetch_all(&mut *tx)
                .await;
            match inserted {
                Ok(rows) => {
                    let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
                    let seq: i64 = row.try_get("seq")?;
                    crate::workspace_feed::mirror_session_event(
                        &mut tx, session_id, seq, kind, payload, &now,
                    )
                    .await?;
                    // A hook error drops `tx`, which rolls the insert back.
                    run_hook(
                        self.hook.as_ref(),
                        &mut tx,
                        AppendedSessionEvent {
                            session_id,
                            seq,
                            kind,
                            payload,
                        },
                    )
                    .await?;
                    tx.commit().await?;
                    return Ok(seq);
                }
                Err(error)
                    if attempt < MAX_APPEND_ATTEMPTS
                        && crate::branch_workspaces::is_unique_violation(&error) =>
                {
                    // Another replica's concurrent append took this `seq`. The
                    // failed statement aborted this transaction (PostgreSQL);
                    // roll it back and retry against the new maximum.
                    tx.rollback().await?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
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
            // Write first on SQLite: the epoch and `MAX(seq)` reads below run
            // before the insert, so in a deferred transaction they would pin a
            // snapshot that a concurrent commit makes unpromotable, failing the
            // insert at once with `SQLITE_BUSY` whatever the busy timeout
            // (<https://www.sqlite.org/rescode.html#busy_snapshot>;
            // `specs/State-Persistence.md`, "A transaction that will write must
            // write first"). `append` needs no lock: its single INSERT … SELECT
            // takes the write lock from its start.
            lock_for_append(&mut tx).await?;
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
                    // A hook error drops `tx`, which rolls the append back.
                    run_hook(
                        self.hook.as_ref(),
                        &mut tx,
                        AppendedSessionEvent {
                            session_id,
                            seq: next,
                            kind,
                            payload,
                        },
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

    /// The session's account-bearing events ([`ACCOUNT_EVENT_KINDS`]) in order,
    /// read through `idx_session_events_account_kinds` ([`account_events_sql`]):
    /// the session's other events, and their payloads, are not visited.
    pub async fn read_account_events(
        &self,
        session_id: &str,
    ) -> SessionEventResult<Vec<SessionEvent>> {
        let sql = portable(self.pool, &account_events_sql()).await?;
        let rows = sqlx::query(&sql).bind(session_id).fetch_all(self.pool).await?;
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

    /// The session's events with `after_seq < seq <= through_seq` (no upper
    /// bound when `through_seq` is `None`), in order, the first `limit` of
    /// them (all for `None`): a page of a gap of the session's stream, read
    /// on the `(session_id, seq)` primary key without the rest of the
    /// history (HHP-M6: a topic's catch-up after a restart reads only what
    /// its ring does not hold).
    pub async fn read_range(
        &self,
        session_id: &str,
        after_seq: i64,
        through_seq: Option<i64>,
        limit: Option<i64>,
    ) -> SessionEventResult<Vec<SessionEvent>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT session_id, seq, kind, payload, created_at
              FROM session_events
             WHERE session_id = ? AND seq > ? AND seq <= ?
             ORDER BY seq ASC
             LIMIT ?
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(session_id)
            .bind(after_seq)
            .bind(through_seq.unwrap_or(i64::MAX))
            .bind(limit.unwrap_or(i64::MAX))
            .fetch_all(self.pool)
            .await?;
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

    /// The durable events of `kind` whose payload contains `needle`, every
    /// session's, in session and sequence order: the session-event index the
    /// session viewer's lineage total searches (an agent's native session id
    /// in its `agent_session_report` events, `specs/LLM-Request-Capture.md`
    /// LRC-AREQ2). `needle` is matched literally (`%`, `_` and `\` are
    /// escaped), so callers verify the decoded payload themselves.
    pub async fn find_with_text(
        &self,
        kind: &str,
        needle: &str,
    ) -> SessionEventResult<Vec<SessionEvent>> {
        let escaped = needle.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let sql = portable(
            self.pool,
            r#"
            SELECT session_id, seq, kind, payload, created_at
              FROM session_events
             WHERE kind = ? AND payload LIKE ? ESCAPE '\'
             ORDER BY session_id ASC, seq ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(kind)
            .bind(format!("%{escaped}%"))
            .fetch_all(self.pool)
            .await?;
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

    /// Append an account-bearing lifecycle event that occurred at `at_ms` in
    /// the canonical durable form `codec` produces (the REST contract's
    /// `SessionEvent` JSON, which the REST server's durable sink and the `.ahr`
    /// stream carry too), so every reader decodes it alike.
    pub async fn append_account_event(
        &self,
        codec: DurableAccountEventCodec,
        session_id: &str,
        event: &SessionAccountEvent,
        at_ms: u64,
    ) -> SessionEventResult<i64> {
        let (kind, payload) = (codec.encode)(event, at_ms)?;
        self.append(session_id, &kind, Some(&payload)).await
    }

    /// Reconstruct the session's current `associated_account`, its account
    /// lineage and any wait-out in progress by replaying its durable event log
    /// (`RAR-AREQ6`), decoding each payload with `codec`. Rows that are not
    /// account-bearing lifecycle events are skipped; a malformed account event
    /// is an error rather than a silently shorter lineage.
    pub async fn replay_account_lineage(
        &self,
        codec: DurableAccountEventCodec,
        session_id: &str,
    ) -> SessionEventResult<AccountLineageReplay> {
        // Only the account-bearing kinds, through their partial index: the
        // daemon replays dormant sessions' lineages on a timer, and reading
        // the whole log here cost every such session's full history per pass.
        let rows = self.read_account_events(session_id).await?;
        let mut replay = AccountLineageReplay::new();
        for row in rows {
            if !ACCOUNT_EVENT_KINDS.contains(&row.kind.as_str()) {
                continue;
            }
            let Some(payload) = row.payload.as_deref() else {
                continue;
            };
            if let Some((event, at_ms)) = (codec.decode)(payload)? {
                replay.apply(&event, at_ms);
            }
        }
        Ok(replay)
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

/// Take the SQLite database writer lock as the first statement of `tx` with a
/// write that matches no row, so the transaction is a writer before it reads
/// (see [`SessionEventStore::append_fenced`]); a no-op on PostgreSQL, whose
/// appends serialize on the primary key.
async fn lock_for_append(tx: &mut Transaction<'_, Any>) -> SessionEventResult<()> {
    if !conn_is_postgres(tx) {
        sqlx::query("UPDATE session_events SET seq = seq WHERE 1 = 0")
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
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

        // HHP-M6: a gap of the stream, bounded on both sides.
        let gap = store.read_range("s1", 1, Some(2), None).await.unwrap();
        assert_eq!(
            gap.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![2]
        );
        assert!(store.read_range("s1", 3, Some(9), None).await.unwrap().is_empty());
        assert_eq!(
            store.read_range("s1", 0, None, None).await.unwrap().len(),
            3
        );
        assert!(store.read_range("other", 0, Some(9), None).await.unwrap().is_empty());
        // A page: the first `limit` of the range, in order.
        assert_eq!(
            store
                .read_range("s1", 0, None, Some(2))
                .await
                .unwrap()
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );

        // Durable cursor persists the consumer position.
        store.ack_cursor("s1", "consumer-a", 2).await.unwrap();
        assert_eq!(store.cursor_of("s1", "consumer-a").await.unwrap(), 2);
        // Monotonic: a lower ack does not lower it.
        store.ack_cursor("s1", "consumer-a", 1).await.unwrap();
        assert_eq!(store.cursor_of("s1", "consumer-a").await.unwrap(), 2);
    }

    /// Two replicas sharing one SQLite file append to the same session at
    /// once: every append succeeds and the sequence numbers are exactly
    /// `1..=n`, with no gap and no duplicate. A `seq` read in one statement
    /// and claimed in another let concurrent appends fail on the write lock
    /// they had to upgrade to.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_from_two_replicas_get_contiguous_seqs() {
        use crate::connection::PoolConfig;

        const PER_REPLICA: i64 = 24;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("events.db");
        let first = Database::open_sqlite_path(&path, &PoolConfig::default())
            .await
            .expect("open the first replica");
        let second = Database::open_sqlite_path(&path, &PoolConfig::default())
            .await
            .expect("open the second replica");

        let mut appends = tokio::task::JoinSet::new();
        for replica in [&first, &second] {
            for n in 0..PER_REPLICA {
                let pool = replica.pool().clone();
                appends.spawn(async move {
                    SessionEventStore::new(&pool)
                        .append("shared", "progress", Some(&format!(r#"{{"n":{n}}}"#)))
                        .await
                });
            }
        }
        let mut seqs = Vec::new();
        while let Some(joined) = appends.join_next().await {
            seqs.push(joined.expect("append task").expect("every concurrent append succeeds"));
        }
        seqs.sort_unstable();
        assert_eq!(seqs, (1..=2 * PER_REPLICA).collect::<Vec<_>>());

        let stored: Vec<i64> = SessionEventStore::new(first.pool())
            .read_after("shared", 0)
            .await
            .expect("read back")
            .into_iter()
            .map(|event| event.seq)
            .collect();
        assert_eq!(stored, (1..=2 * PER_REPLICA).collect::<Vec<_>>());
    }

    /// A per-test log file (Test writing guidelines: each test owns one log;
    /// its path and size are printed only when the test fails).
    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-local-db-test-logs");
            std::fs::create_dir_all(&dir).expect("create test log dir");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("create test log file");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            use std::io::Write as _;
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;
                let size = self.file.metadata().map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// A file-backed (WAL) database with a pool wide enough for real writer
    /// contention; the in-memory database is a single connection and cannot
    /// race.
    async fn open_contended_file_db(dir: &std::path::Path) -> Database {
        let database_url = format!("sqlite:{}", dir.join("state.db").display());
        Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 8,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database")
    }

    /// Regression (Self-Hosted-Fleet M4 verification): concurrent appends to
    /// one session on a file-backed SQLite database all succeed, each with a
    /// distinct seq, and together they form a gap-free 1..=N stream.
    ///
    /// The unfixed `append` read `MAX(seq)` in a deferred transaction and
    /// then inserted. Once another connection committed in between, the
    /// transaction's read snapshot could not be promoted to a writer and the
    /// insert failed at once with `SQLITE_BUSY` (`database is locked`), which
    /// the busy timeout cannot wait out; under contention every bounded retry
    /// lost the same way and the append surfaced the error (a 500 on the
    /// server). `specs/State-Persistence.md`: "A transaction that will write
    /// must write first".
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_to_one_session_all_succeed_on_sqlite() {
        const WRITERS: usize = 8;
        const APPENDS_PER_WRITER: usize = 40;
        let mut log = TestLog::new("session-events-concurrent-append");
        let temp = tempfile::tempdir().expect("create SQLite test directory");
        let db = std::sync::Arc::new(open_contended_file_db(temp.path()).await);

        let mut writers = tokio::task::JoinSet::new();
        for writer in 0..WRITERS {
            let db = std::sync::Arc::clone(&db);
            writers.spawn(async move {
                let store = SessionEventStore::new(db.pool());
                let mut seqs = Vec::with_capacity(APPENDS_PER_WRITER);
                for n in 0..APPENDS_PER_WRITER {
                    let payload = format!(r#"{{"writer":{writer},"n":{n}}}"#);
                    let seq = store
                        .append("sess-contended", "progress", Some(&payload))
                        .await
                        .map_err(|error| format!("writer {writer} append {n}: {error}"))?;
                    seqs.push(seq);
                }
                Ok::<_, String>(seqs)
            });
        }
        let mut seqs = Vec::with_capacity(WRITERS * APPENDS_PER_WRITER);
        let mut failures = Vec::new();
        while let Some(joined) = writers.join_next().await {
            match joined.expect("writer task panicked") {
                Ok(writer_seqs) => seqs.extend(writer_seqs),
                Err(failure) => failures.push(failure),
            }
        }
        log.record(format!(
            "appended {} events, {} writers failed: {failures:?}",
            seqs.len(),
            failures.len()
        ));
        assert!(
            failures.is_empty(),
            "every concurrent append must succeed: {failures:?}"
        );

        seqs.sort_unstable();
        let expected: Vec<i64> = (1..=(WRITERS * APPENDS_PER_WRITER) as i64).collect();
        assert_eq!(seqs, expected, "distinct, gap-free seqs");
        let stored = SessionEventStore::new(db.pool())
            .read_after("sess-contended", 0)
            .await
            .expect("read back the stream");
        assert_eq!(
            stored.iter().map(|event| event.seq).collect::<Vec<_>>(),
            expected,
            "the durable stream holds every append once, in seq order"
        );
        log.record("passed");
    }

    /// The epoch-fenced append reads before it writes too (the shard epoch,
    /// then `MAX(seq)`), so it writes first as well: concurrent fenced appends
    /// on SQLite all succeed with distinct, gap-free seqs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_fenced_appends_all_succeed_on_sqlite() {
        const WRITERS: usize = 8;
        const APPENDS_PER_WRITER: usize = 25;
        let mut log = TestLog::new("session-events-concurrent-fenced-append");
        let temp = tempfile::tempdir().expect("create SQLite test directory");
        let db = std::sync::Arc::new(open_contended_file_db(temp.path()).await);

        let mut writers = tokio::task::JoinSet::new();
        for writer in 0..WRITERS {
            let db = std::sync::Arc::clone(&db);
            writers.spawn(async move {
                let store = SessionEventStore::new(db.pool());
                let mut seqs = Vec::with_capacity(APPENDS_PER_WRITER);
                for n in 0..APPENDS_PER_WRITER {
                    // No `shards` row: the unfenced single-node case appends.
                    let seq = store
                        .append_fenced("cell", "shard", 1, "sess-fenced", "progress", None)
                        .await
                        .map_err(|error| format!("writer {writer} append {n}: {error}"))?
                        .ok_or_else(|| format!("writer {writer} append {n} was fenced"))?;
                    seqs.push(seq);
                }
                Ok::<_, String>(seqs)
            });
        }
        let mut seqs = Vec::new();
        let mut failures = Vec::new();
        while let Some(joined) = writers.join_next().await {
            match joined.expect("writer task panicked") {
                Ok(writer_seqs) => seqs.extend(writer_seqs),
                Err(failure) => failures.push(failure),
            }
        }
        log.record(format!(
            "appended {} fenced events, failures: {failures:?}",
            seqs.len()
        ));
        assert!(
            failures.is_empty(),
            "every concurrent fenced append must succeed: {failures:?}"
        );
        seqs.sort_unstable();
        let expected: Vec<i64> = (1..=(WRITERS * APPENDS_PER_WRITER) as i64).collect();
        assert_eq!(seqs, expected, "distinct, gap-free seqs");
        log.record("passed");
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

    /// Write `events` as `.ahr` agent-event frames exactly as the REST
    /// server's events stream does (session-info tag, the event's JSON
    /// payload), then read the file back and decode every frame.
    fn ahr_round_trip(
        dir: &std::path::Path,
        name: &str,
        events: &[ah_rest_api_contract::SessionEvent],
    ) -> Vec<ah_rest_api_contract::SessionEvent> {
        use ah_recorder::ahr_events::AhrEvent;
        use ah_recorder::format::{EVENT_TAG_SESSION_INFO, RecAgentEvent, Record};
        use ah_recorder::reader::AhrReader;
        use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};

        let path = dir.join(format!("{name}.ahr"));
        let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create .ahr");
        for (index, event) in events.iter().enumerate() {
            let (_, payload) =
                ah_rest_api_contract::durable_session_event(event).expect("encode event");
            writer
                .append_record(Record::AgentEvent(RecAgentEvent::new(
                    now_ns(),
                    u32::try_from(index).expect("small index"),
                    EVENT_TAG_SESSION_INFO,
                    payload.into_bytes(),
                )))
                .expect("append frame");
        }
        writer.finalize().expect("finalize .ahr");

        let mut reader = AhrReader::new(&path).expect("open .ahr");
        let mut decoded = Vec::new();
        while let Some(block) = reader.read_next_block().expect("read block") {
            for frame in block {
                if let AhrEvent::AgentEvent { payload, .. } = frame {
                    decoded.push(serde_json::from_slice(&payload).expect("decode frame"));
                }
            }
        }
        decoded
    }

    /// Append a REST-contract event in its canonical durable form, exactly as
    /// the REST server's durable sink does.
    async fn append_contract_event(
        store: &SessionEventStore<'_>,
        session_id: &str,
        event: &ah_rest_api_contract::SessionEvent,
    ) {
        let (kind, payload) =
            ah_rest_api_contract::durable_session_event(event).expect("encode event");
        store.append(session_id, &kind, Some(&payload)).await.unwrap();
    }

    #[tokio::test]
    async fn test_ahr_stream_records_and_reconstructs_account_lineage_events() {
        use ah_domain_types::{
            AccountLineageReason, RateLimitWaitMode, RateLimitWaitOutcome, SessionLlmPolicySummary,
        };
        use ah_rest_api_contract::SessionEvent as ApiEvent;

        let db = Database::open_in_memory().await.unwrap();
        let store = SessionEventStore::new(db.pool());
        let ahr_dir = tempfile::tempdir().expect("tempdir");
        let policy = SessionLlmPolicySummary {
            allowed_providers: Some(vec!["anthropic".into()]),
            allowed_accounts: Some(vec!["acct-1".into(), "acct-2".into()]),
            history_exposed_repositories: vec!["repo-company-a".into()],
        };

        // SessionStarted("acct-1") -> SessionWaitingForRateLimitReset("acct-1",
        // 300 s) -> SessionRateLimitWaitCompleted("acct-1") ->
        // SessionAccountSwitched("acct-1" -> "acct-2").
        let stream = vec![
            ApiEvent::session_started_bound(
                Some("acct-1"),
                Some("anthropic"),
                Some(&policy),
                1_000,
            ),
            ApiEvent::session_waiting_for_rate_limit_reset(
                "acct-1",
                Some("anthropic".into()),
                Some("5h".into()),
                301_000,
                300,
                RateLimitWaitMode::ParkDormant,
                1_000,
            ),
            ApiEvent::session_rate_limit_wait_completed(
                "acct-1",
                RateLimitWaitOutcome::ResumedSameAccount,
                301_500,
            ),
            ApiEvent::session_account_switched(
                Some("acct-1"),
                "acct-2",
                Some("anthropic"),
                AccountLineageReason::RateLimit,
                900_000,
            ),
        ];

        // (a) The durable `session_events` log.
        for event in &stream {
            append_contract_event(&store, "sess-acct", event).await;
        }
        let rows = store.read_after("sess-acct", 0).await.unwrap();
        assert_eq!(
            rows.iter().map(|row| row.kind.as_str()).collect::<Vec<_>>(),
            vec![
                "session_started",
                "session_waiting_for_rate_limit_reset",
                "session_rate_limit_wait_completed",
                "session_account_switched",
            ]
        );
        let durable = store
            .replay_account_lineage(
                ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
                "sess-acct",
            )
            .await
            .unwrap();
        assert_eq!(durable.associated_account(), Some("acct-2"));
        assert_eq!(durable.account_lineage().len(), 2);
        assert_eq!(durable.account_lineage()[0].account, "acct-1");
        assert_eq!(
            durable.account_lineage()[0].reason,
            AccountLineageReason::Initial
        );
        assert_eq!(durable.account_lineage()[1].account, "acct-2");
        assert_eq!(
            durable.account_lineage()[1].reason,
            AccountLineageReason::RateLimit
        );
        assert_eq!(durable.account_lineage()[1].at_ms, 900_000);
        assert_eq!(durable.active_wait(), None);
        // The policy recorded on SessionStarted is reconstructed too.
        assert_eq!(
            durable.affinity().effective_allowed_accounts,
            Some(vec!["acct-1".to_string(), "acct-2".to_string()])
        );
        assert_eq!(
            durable.affinity().history_exposed_repositories,
            vec!["repo-company-a".to_string()]
        );

        // (b) Real `.ahr` frames: every event round-trips and the replay is
        // the same, deterministically.
        let decoded = ahr_round_trip(ahr_dir.path(), "switched", &stream);
        assert_eq!(decoded, stream);
        let from_ahr = ah_rest_api_contract::replay_account_lineage(&decoded);
        assert_eq!(from_ahr, durable);
        assert_eq!(
            ah_rest_api_contract::replay_account_lineage(&decoded),
            from_ahr,
            "replay is deterministic"
        );

        // SessionResumed carries the re-bound account; resuming on the same
        // account does not extend the lineage, and its frame round-trips.
        let resumed = ApiEvent::from_account_event(
            &ah_domain_types::SessionAccountEvent::SessionResumed {
                account: Some("acct-2".into()),
            },
            950_000,
        );
        let mut with_resume = stream.clone();
        with_resume.push(resumed);
        let decoded = ahr_round_trip(ahr_dir.path(), "resumed", &with_resume);
        assert_eq!(decoded, with_resume);
        let resumed_replay = ah_rest_api_contract::replay_account_lineage(&decoded);
        assert_eq!(resumed_replay.associated_account(), Some("acct-2"));
        assert_eq!(resumed_replay.account_lineage().len(), 2);

        // Negative control: SessionStarted and the wait-out alone keep the
        // session on "acct-1" with a single lineage entry, in both stores.
        let waits_only = &stream[..3];
        for event in waits_only {
            append_contract_event(&store, "sess-wait", event).await;
        }
        let durable_waits = store
            .replay_account_lineage(
                ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
                "sess-wait",
            )
            .await
            .unwrap();
        assert_eq!(durable_waits.associated_account(), Some("acct-1"));
        assert_eq!(durable_waits.account_lineage().len(), 1);
        let ahr_waits = ah_rest_api_contract::replay_account_lineage(&ahr_round_trip(
            ahr_dir.path(),
            "waits",
            waits_only,
        ));
        assert_eq!(ahr_waits, durable_waits);
        // Mid-wait, the replay reports the wait in progress on the same account.
        let mid_wait = ah_rest_api_contract::replay_account_lineage(&stream[..2]);
        let wait = mid_wait.active_wait().expect("a wait-out is in progress");
        assert_eq!(wait.account, "acct-1");
        assert_eq!(wait.reset_at_ms, 301_000);
        assert_eq!(mid_wait.associated_account(), Some("acct-1"));
    }
}
