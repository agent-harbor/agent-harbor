// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Buffered wait events — the storage half of `wait` operations
//! (`specs/Graph-Workflows.md` §"Shared operation API",
//! `specs/Trigger-Bindings.md` §"Dispatch semantics"; milestone GW2).
//!
//! A producer delivers an event to a task; a `wait` operation of that task
//! consumes one event matching its name (and correlation key, if it declares
//! one). The REST server owns what an event means for a wait; this store owns
//! the guarantees that have to hold across every replica of an active-active
//! fleet, and that only the database can give:
//!
//! - **Buffered, not lost.** An event is stored when it is delivered, whether
//!   or not a wait for it exists, so an event that arrives before its wait —
//!   or while no replica is evaluating the wait — is still found by it.
//! - **Delivered once.** [`TaskWaitEventStore::deliver`] is a
//!   uniqueness-enforced insert on (task, event id); a producer's redelivery
//!   of the same id is recognised and answered with the event already held.
//! - **Consumed once.** [`TaskWaitEventStore::consume`] claims an unconsumed
//!   row with a conditional update, so of two waits racing for one event
//!   exactly one gets it; and a partial unique index on (task, consumer)
//!   refuses a second event for one wait, so two replicas evaluating the same
//!   wait cannot each consume an event.
//! - **First registered, first served.** An event goes to the
//!   earliest-registered wait that can take it, decided by the consuming
//!   statement itself from the waits' registrations
//!   ([`crate::WaitRegistration`]), never by which replica reads first.
//! - **Bounded.** The per-task buffer quota is a predicate of the delivery
//!   insert, serialized per task on PostgreSQL by an advisory lock (as
//!   `task_operations` serializes its inserts), so concurrent deliveries
//!   cannot overshoot it; a full buffer is a refusal the producer retries.
//!   Events older than the retention horizon are purged inside delivery.
//!
//! Every statement names the organization in its `WHERE` clause and runs in a
//! tenant transaction ([`crate::Database::begin_tenant_tx`]), which on hosted
//! PostgreSQL carries the signed org context the forced tenant floor on
//! `task_wait_events` checks. That holds for the operation progress driver
//! too: it consumes an event for a wait with request authority signed for
//! the wait's own organization, so no background login holds any authority
//! on this relation.

use sqlx::{Any, Row};

use crate::dialect::portable_conn;

/// The columns every read selects, in the order [`TaskWaitEventStore::map_row`]
/// reads them.
const SELECT_COLUMNS: &str = "task_id, event_id, event_name, correlation, payload, received_at, \
     consumed_by_operation, consumed_at";

/// The advisory-lock namespace that serializes one task's deliveries on
/// PostgreSQL. Distinct from every other namespace in the schema.
const DELIVER_LOCK_NAMESPACE: &str = "ah.task_wait_events.deliver:";

/// How many times [`TaskWaitEventStore::consume`] re-reads after losing a
/// race for the oldest matching event before it reports none. Each loss means
/// another wait consumed an event, so the bound is only reached when more
/// waits than events contend.
const MAX_CONSUME_ROUNDS: usize = 16;

/// One stored wait event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitEventRow {
    pub task_id: String,
    /// The producer's stable identity for the event.
    pub event_id: String,
    pub event_name: String,
    /// `None` when the event carries no correlation key.
    pub correlation: Option<String>,
    /// The payload as canonical JSON text.
    pub payload: String,
    /// RFC 3339, in [`crate::db_time`]-independent fixed UTC form so that the
    /// text orders as the instant does.
    pub received_at: String,
    /// The wait operation that consumed the event.
    pub consumed_by: Option<String>,
    pub consumed_at: Option<String>,
}

/// What [`TaskWaitEventStore::deliver`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliverOutcome {
    /// The event is now buffered.
    Accepted,
    /// The task already holds an event with this id; it is returned as held.
    Duplicate(Box<WaitEventRow>),
    /// The task already buffers its quota of unconsumed events; nothing was
    /// stored.
    BufferFull,
}

/// Which events a wait consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitEventMatch<'a> {
    pub event_name: &'a str,
    /// When `Some`, only an event carrying exactly this correlation key.
    pub correlation: Option<&'a str>,
    /// When `Some`, only an event received strictly before this instant (the
    /// fixed form of [`wait_event_timestamp`]): a wait with a timeout does not
    /// consume an event that arrived after it gave up.
    pub received_before: Option<&'a str>,
}

impl WaitEventMatch<'_> {
    /// The extra predicates this match adds to a query over the unconsumed
    /// rows aliased `e`: the correlation (bound first) and the receipt
    /// horizon (bound second).
    fn filters(&self) -> String {
        let mut filters = String::new();
        if self.correlation.is_some() {
            filters.push_str(" AND e.correlation = ?");
        }
        if self.received_before.is_some() {
            filters.push_str(" AND e.received_at < ?");
        }
        filters
    }
}

/// One organization's view of the buffered wait events.
pub struct TaskWaitEventStore<'a> {
    database: &'a crate::Database,
    tenant: &'a crate::tenant::TenantContext,
}

use crate::branch_workspaces::is_unique_violation;

impl<'a> TaskWaitEventStore<'a> {
    /// A store scoped to `tenant`'s organization: every statement runs in
    /// the organization's tenant transaction.
    pub fn new(database: &'a crate::Database, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { database, tenant }
    }

    fn org(&self) -> &str {
        self.tenant.org_id().as_str()
    }

    async fn begin(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        self.database.begin_tenant_tx(self.org()).await
    }

    /// The placeholder for the organization id (`uuid` on PostgreSQL, which
    /// the composite task reference requires; `TEXT` on SQLite).
    fn org_param(conn: &mut sqlx::AnyConnection) -> &'static str {
        if crate::db_time::conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        }
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<WaitEventRow> {
        let correlation: String = row.try_get("correlation")?;
        Ok(WaitEventRow {
            task_id: row.try_get("task_id")?,
            event_id: row.try_get("event_id")?,
            event_name: row.try_get("event_name")?,
            correlation: (!correlation.is_empty()).then_some(correlation),
            payload: row.try_get("payload")?,
            received_at: row.try_get("received_at")?,
            consumed_by: row.try_get("consumed_by_operation")?,
            consumed_at: row.try_get("consumed_at")?,
        })
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
        event_id: &str,
    ) -> crate::Result<Option<WaitEventRow>> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM task_wait_events \
                 WHERE org_id = {org} AND task_id = ? AND event_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(event_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    async fn consumed_by_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
        operation_id: &str,
    ) -> crate::Result<Option<WaitEventRow>> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM task_wait_events \
                 WHERE org_id = {org} AND task_id = ? AND consumed_by_operation = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(operation_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    /// Buffer a delivered event, unless the task already holds one with the
    /// same id or already buffers `buffer_limit` unconsumed events.
    ///
    /// Events received before `expire_before` (RFC 3339, same fixed form as
    /// `received_at`) are purged first, consumed or not: that is the
    /// retention horizon within which an early event stays discoverable.
    ///
    /// The insert decides: `ON CONFLICT DO NOTHING` on the (task, event id)
    /// key makes it exclusive across replicas, and the quota is a predicate of
    /// the same statement. On PostgreSQL the deliveries of one task serialize
    /// on an advisory lock first, without which READ COMMITTED would let
    /// concurrent deliveries each count the others out. On SQLite the purge —
    /// a write — is the transaction's first statement, so the transaction is a
    /// writer from the start (a read-first SQLite transaction that promotes
    /// itself fails with SQLITE_BUSY_SNAPSHOT under a concurrent writer).
    pub async fn deliver(
        &self,
        row: &WaitEventRow,
        buffer_limit: usize,
        expire_before: &str,
    ) -> crate::Result<DeliverOutcome> {
        let limit = i64::try_from(buffer_limit)
            .map_err(|_| crate::Error::generic("wait-event buffer limit is out of range"))?;
        let mut tx = self.begin().await?;
        if crate::db_time::conn_is_postgres(tx.as_mut()) {
            sqlx::query(
                "SELECT pg_catalog.pg_advisory_xact_lock( \
                   pg_catalog.hashtextextended($1, 0))",
            )
            .bind(format!(
                "{DELIVER_LOCK_NAMESPACE}{}:{}",
                self.org(),
                row.task_id
            ))
            .execute(tx.as_mut())
            .await?;
        }
        let org = Self::org_param(tx.as_mut());
        let purge = portable_conn(
            tx.as_mut(),
            &format!(
                "DELETE FROM task_wait_events \
                 WHERE org_id = {org} AND task_id = ? AND received_at < ?"
            ),
        );
        sqlx::query(&purge)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(expire_before)
            .execute(tx.as_mut())
            .await?;
        let insert = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO task_wait_events (\
                     org_id, task_id, event_id, event_name, correlation, payload, received_at, \
                     consumed_by_operation, consumed_at) \
                 SELECT {org}, ?, ?, ?, ?, ?, ?, NULL, NULL \
                 WHERE (SELECT COUNT(*) FROM task_wait_events \
                        WHERE org_id = {org} AND task_id = ? \
                          AND consumed_by_operation IS NULL) < ? \
                 ON CONFLICT DO NOTHING"
            ),
        );
        let inserted = sqlx::query(&insert)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(&row.event_id)
            .bind(&row.event_name)
            .bind(row.correlation.as_deref().unwrap_or(""))
            .bind(&row.payload)
            .bind(&row.received_at)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(limit)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        let outcome = if inserted == 1 {
            DeliverOutcome::Accepted
        } else if let Some(existing) = self.get_on(tx.as_mut(), &row.task_id, &row.event_id).await?
        {
            DeliverOutcome::Duplicate(Box::new(existing))
        } else {
            DeliverOutcome::BufferFull
        };
        tx.commit().await?;
        Ok(outcome)
    }

    /// The predicate, over an unconsumed event `e`, the wait asking (`me`,
    /// already joined by the caller) and another wait of the task (`o`),
    /// that `o` holds `e` back from `me`: `o` was registered before `me` (by
    /// `wait_registered_at`, then operation id; [`crate::WaitRegistration`]),
    /// is still unsettled, holds no event yet, matches the event's name and
    /// correlation, and its horizon admits the event — so `o` is served
    /// first. Binds nothing.
    const HELD_BACK_BY: &'static str = "o.org_id = e.org_id AND o.task_id = e.task_id \
         AND o.operation_id <> me.operation_id \
         AND o.wait_event_name = e.event_name \
         AND (o.wait_correlation IS NULL OR o.wait_correlation = e.correlation) \
         AND (o.wait_received_before IS NULL OR e.received_at < o.wait_received_before) \
         AND o.status IN ('pending', 'running') \
         AND (o.wait_registered_at < me.wait_registered_at \
              OR (o.wait_registered_at = me.wait_registered_at \
                  AND o.operation_id < me.operation_id)) \
         AND NOT EXISTS (\
             SELECT 1 FROM task_wait_events c \
             WHERE c.org_id = o.org_id AND c.task_id = o.task_id \
               AND c.consumed_by_operation = o.operation_id)";

    /// The `FROM`/`WHERE` of the unconsumed events of the task matching
    /// `matching`, aliased `e`. Binds, in order: organization, task, event
    /// name, and the correlation and horizon of `matching` when present.
    fn matching_events(org: &str, matching: &WaitEventMatch<'_>) -> String {
        let filters = matching.filters();
        format!(
            "FROM task_wait_events e \
             WHERE e.org_id = {org} AND e.task_id = ? AND e.event_name = ?{filters} \
               AND e.consumed_by_operation IS NULL"
        )
    }

    /// The `FROM`/`WHERE` of the events `operation_id` may take NOW, aliased
    /// `e`: unconsumed, matching `matching`, and not owed to an earlier wait.
    ///
    /// **First registered, first served.** An event goes to the
    /// earliest-registered wait that can take it, whichever replica evaluates
    /// which wait first. The last predicate refuses this wait an event that
    /// another wait of the task holds back ([`Self::HELD_BACK_BY`]): that
    /// wait is served first, and this one takes the next matching event.
    /// The registrations are columns the operation's insert wrote, read in
    /// the same statement as the claim, so the order is the database's, not
    /// a reader's.
    ///
    /// Binds, in order: those of [`Self::matching_events`], then
    /// `operation_id`.
    fn candidates(org: &str, matching: &WaitEventMatch<'_>) -> String {
        let events = Self::matching_events(org, matching);
        let held_back_by = Self::HELD_BACK_BY;
        format!(
            "{events} \
               AND NOT EXISTS (\
                   SELECT 1 FROM task_operations me, task_operations o \
                   WHERE me.org_id = e.org_id AND me.task_id = e.task_id \
                     AND me.operation_id = ? AND {held_back_by})"
        )
    }

    /// The wait that holds back from `operation_id` the oldest event matching
    /// `matching` ([`Self::HELD_BACK_BY`]): the earliest-registered wait that
    /// could take that event. `None` when no matching event is held back —
    /// there is none, or `operation_id` may take it.
    ///
    /// First registered, first served makes a later wait depend on the
    /// earlier ones being evaluated: until the holder consumes its event (or
    /// settles, or gives up), the later wait cannot take the event after it.
    /// A reader of the later wait therefore brings the holder forward first
    /// (`specs/Graph-Workflows.md`, "Shared operation API": a read brings the
    /// operation up to date), so a read always makes progress whichever wait
    /// is read, and in whatever order the waits were registered.
    pub async fn holder(
        &self,
        task_id: &str,
        operation_id: &str,
        matching: WaitEventMatch<'_>,
    ) -> crate::Result<Option<String>> {
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let filters = matching.filters();
        let held_back_by = Self::HELD_BACK_BY;
        // A join rather than the NOT EXISTS of `candidates`: the statement
        // returns the holding waits themselves, oldest event first, then
        // earliest registration. Binds as `candidates` does.
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT o.operation_id AS holder                  FROM task_wait_events e, task_operations me, task_operations o                  WHERE e.org_id = {org} AND e.task_id = ? AND e.event_name = ?{filters}                    AND e.consumed_by_operation IS NULL                    AND me.org_id = e.org_id AND me.task_id = e.task_id                    AND me.operation_id = ? AND {held_back_by}                  ORDER BY e.received_at, e.event_id, o.wait_registered_at, o.operation_id                  LIMIT 1"
            ),
        );
        let mut query = sqlx::query_as::<_, (String,)>(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(matching.event_name);
        if let Some(correlation) = matching.correlation {
            query = query.bind(correlation);
        }
        if let Some(before) = matching.received_before {
            query = query.bind(before);
        }
        let holder = query.bind(operation_id).fetch_optional(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(holder.map(|(holder,)| holder))
    }

    /// A wait other than `operation_id` that has consumed an event matching
    /// `matching` but not recorded it yet: it is still unsettled. The oldest
    /// such event first. `None` when there is none.
    ///
    /// A wait's consumption is two writes: the event's claim here, then the
    /// operation's record. Between the two — another replica's request or
    /// progress pass is about to record it, or the replica stopped there —
    /// the event no longer holds back anyone ([`Self::holder`] sees it
    /// consumed), but the consumer's record does not show it. A reader of a
    /// later wait brings that consumer forward as it does a holder, so a read
    /// that returns has seen the event served whichever replica claimed it.
    /// Bringing it forward is a read-back of its own claim
    /// ([`Self::consume`]), never a second consumption.
    pub async fn unrecorded_consumer(
        &self,
        task_id: &str,
        operation_id: &str,
        matching: WaitEventMatch<'_>,
    ) -> crate::Result<Option<String>> {
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let filters = matching.filters();
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT o.operation_id AS consumer \
                 FROM task_wait_events e, task_operations o \
                 WHERE e.org_id = {org} AND e.task_id = ? AND e.event_name = ?{filters} \
                   AND e.consumed_by_operation IS NOT NULL \
                   AND e.consumed_by_operation <> ? \
                   AND o.org_id = e.org_id AND o.task_id = e.task_id \
                   AND o.operation_id = e.consumed_by_operation \
                   AND o.status IN ('pending', 'running') \
                 ORDER BY e.received_at, e.event_id \
                 LIMIT 1"
            ),
        );
        let mut query = sqlx::query_as::<_, (String,)>(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(matching.event_name);
        if let Some(correlation) = matching.correlation {
            query = query.bind(correlation);
        }
        if let Some(before) = matching.received_before {
            query = query.bind(before);
        }
        let consumer = query.bind(operation_id).fetch_optional(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(consumer.map(|(consumer,)| consumer))
    }

    /// The event `operation_id` consumes: the one it already consumed, or
    /// else the oldest event it may take now ([`Self::candidates`]: matching,
    /// unconsumed, and not owed to an earlier-registered wait), claimed for
    /// it now. `None` when there is no such event yet.
    ///
    /// The claim is ONE conditional update — the oldest candidate row, only
    /// if still unconsumed, and only if this operation consumed nothing yet —
    /// so it is atomic on both backends and is the transaction's first
    /// statement on SQLite. A claim that loses to another wait (zero rows)
    /// tries again while a candidate remains; one that loses to a concurrent
    /// claim for the SAME operation (the unique consumer index refuses it)
    /// reads that claim back. Either way at most one event is ever consumed
    /// per wait and per event.
    pub async fn consume(
        &self,
        task_id: &str,
        operation_id: &str,
        matching: WaitEventMatch<'_>,
        consumed_at: &str,
    ) -> crate::Result<Option<WaitEventRow>> {
        for _ in 0..MAX_CONSUME_ROUNDS {
            let mut tx = self.begin().await?;
            let org = Self::org_param(tx.as_mut());
            let candidates = Self::candidates(org, &matching);
            let sql = portable_conn(
                tx.as_mut(),
                &format!(
                    "UPDATE task_wait_events \
                     SET consumed_by_operation = ?, consumed_at = ? \
                     WHERE org_id = {org} AND task_id = ? AND consumed_by_operation IS NULL \
                       AND event_id = (\
                           SELECT e.event_id {candidates} \
                           ORDER BY e.received_at, e.event_id LIMIT 1) \
                       AND NOT EXISTS (\
                           SELECT 1 FROM task_wait_events \
                           WHERE org_id = {org} AND task_id = ? \
                             AND consumed_by_operation = ?)"
                ),
            );
            let mut query = sqlx::query(&sql)
                .bind(operation_id)
                .bind(consumed_at)
                .bind(self.org())
                .bind(task_id)
                .bind(self.org())
                .bind(task_id)
                .bind(matching.event_name);
            if let Some(correlation) = matching.correlation {
                query = query.bind(correlation);
            }
            if let Some(before) = matching.received_before {
                query = query.bind(before);
            }
            let claimed = match query
                .bind(operation_id)
                .bind(self.org())
                .bind(task_id)
                .bind(operation_id)
                .execute(tx.as_mut())
                .await
            {
                Ok(result) => result.rows_affected(),
                Err(error) if is_unique_violation(&error) => {
                    // A concurrent claim for this same operation won; read
                    // it back in a fresh transaction.
                    tx.rollback().await?;
                    return self.consumed_by(task_id, operation_id).await;
                }
                Err(error) => return Err(error.into()),
            };
            let held = self.consumed_by_on(tx.as_mut(), task_id, operation_id).await?;
            tx.commit().await?;
            if held.is_some() || claimed == 1 {
                return Ok(held);
            }
            // Nothing claimed and nothing held: either no event is this
            // wait's to take, or another wait took the oldest candidate
            // between this transaction's snapshot and its update. Only the
            // second is worth another look.
            if !self.has_candidate(task_id, operation_id, matching).await? {
                return Ok(None);
            }
        }
        Err(crate::Error::generic(format!(
            "wait operation {operation_id} lost {MAX_CONSUME_ROUNDS} consecutive races for an \
             event; retry"
        )))
    }

    /// Whether `operation_id` has an event it may take now.
    async fn has_candidate(
        &self,
        task_id: &str,
        operation_id: &str,
        matching: WaitEventMatch<'_>,
    ) -> crate::Result<bool> {
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let candidates = Self::candidates(org, &matching);
        let sql = portable_conn(
            tx.as_mut(),
            &format!("SELECT COUNT(*) AS pending {candidates}"),
        );
        let mut query = sqlx::query_as::<_, (i64,)>(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(matching.event_name);
        if let Some(correlation) = matching.correlation {
            query = query.bind(correlation);
        }
        if let Some(before) = matching.received_before {
            query = query.bind(before);
        }
        let (count,) = query.bind(operation_id).fetch_one(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(count > 0)
    }

    /// The event `operation_id` consumed, if it consumed one.
    pub async fn consumed_by(
        &self,
        task_id: &str,
        operation_id: &str,
    ) -> crate::Result<Option<WaitEventRow>> {
        let mut tx = self.begin().await?;
        let row = self.consumed_by_on(tx.as_mut(), task_id, operation_id).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// One event of a task.
    pub async fn get(&self, task_id: &str, event_id: &str) -> crate::Result<Option<WaitEventRow>> {
        let mut tx = self.begin().await?;
        let row = self.get_on(tx.as_mut(), task_id, event_id).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// A task's events, oldest first.
    pub async fn list(&self, task_id: &str) -> crate::Result<Vec<WaitEventRow>> {
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLUMNS} FROM task_wait_events \
                 WHERE org_id = {org} AND task_id = ? ORDER BY received_at, event_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(self.org()).bind(task_id).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        rows.iter().map(Self::map_row).collect()
    }
}

/// The fixed RFC 3339 form `received_at`/`consumed_at` are written in:
/// UTC with microseconds and a `Z`, so lexical order is instant order.
pub fn wait_event_timestamp(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tenant::{TenantContext, TenantId};

    async fn seeded(task_ids: &[&str]) -> crate::Database {
        let db = crate::Database::open_in_memory().await.expect("open db");
        for task_id in task_ids {
            sqlx::query("INSERT INTO tasks (id, prompt) VALUES (?, 'p')")
                .bind(*task_id)
                .execute(db.pool())
                .await
                .expect("seed task");
        }
        db
    }

    fn event(
        task_id: &str,
        id: &str,
        name: &str,
        correlation: Option<&str>,
        at: &str,
    ) -> WaitEventRow {
        WaitEventRow {
            task_id: task_id.into(),
            event_id: id.into(),
            event_name: name.into(),
            correlation: correlation.map(str::to_string),
            payload: format!("{{\"id\":\"{id}\"}}"),
            received_at: at.into(),
            consumed_by: None,
            consumed_at: None,
        }
    }

    const EPOCH: &str = "2000-01-01T00:00:00.000000Z";

    fn by_name(name: &str) -> WaitEventMatch<'_> {
        WaitEventMatch {
            event_name: name,
            correlation: None,
            received_before: None,
        }
    }

    #[tokio::test]
    async fn delivery_is_exclusive_per_event_id_and_reports_the_held_event() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        let first = event("t1", "e1", "approval", None, "2026-10-10T00:00:01.000000Z");
        assert_eq!(
            store.deliver(&first, 10, EPOCH).await.unwrap(),
            DeliverOutcome::Accepted
        );
        let mut again = first.clone();
        again.payload = "{\"second\":true}".into();
        match store.deliver(&again, 10, EPOCH).await.unwrap() {
            DeliverOutcome::Duplicate(held) => assert_eq!(*held, first),
            other => panic!("expected the held event, got {other:?}"),
        }
        assert_eq!(store.list("t1").await.unwrap(), vec![first]);
    }

    #[tokio::test]
    async fn the_buffer_quota_counts_only_unconsumed_events_and_retention_purges() {
        let db = seeded(&["t1", "t2"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        for (id, at) in [
            ("e1", "2026-10-10T00:00:01.000000Z"),
            ("e2", "2026-10-10T00:00:02.000000Z"),
        ] {
            assert_eq!(
                store.deliver(&event("t1", id, "x", None, at), 2, EPOCH).await.unwrap(),
                DeliverOutcome::Accepted
            );
        }
        let third = event("t1", "e3", "x", None, "2026-10-10T00:00:03.000000Z");
        assert_eq!(
            store.deliver(&third, 2, EPOCH).await.unwrap(),
            DeliverOutcome::BufferFull
        );
        // Another task's buffer is its own.
        assert_eq!(
            store
                .deliver(
                    &event("t2", "e3", "x", None, "2026-10-10T00:00:03.000000Z"),
                    2,
                    EPOCH
                )
                .await
                .unwrap(),
            DeliverOutcome::Accepted
        );
        // Consuming one frees a slot.
        let consumed = store
            .consume("t1", "op_a", by_name("x"), "2026-10-10T00:00:04.000000Z")
            .await
            .unwrap()
            .expect("an event to consume");
        assert_eq!(consumed.event_id, "e1");
        assert_eq!(
            store.deliver(&third, 2, EPOCH).await.unwrap(),
            DeliverOutcome::Accepted
        );
        // Everything received before the horizon goes, consumed or not.
        let late = event("t1", "e4", "x", None, "2026-10-10T00:00:05.000000Z");
        store.deliver(&late, 10, "2026-10-10T00:00:03.000000Z").await.unwrap();
        let left: Vec<String> =
            store.list("t1").await.unwrap().into_iter().map(|row| row.event_id).collect();
        assert_eq!(left, ["e3", "e4"]);
    }

    #[tokio::test]
    async fn each_event_is_consumed_once_oldest_first_and_each_wait_consumes_one() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        for (id, correlation, at) in [
            ("late", None, "2026-10-10T00:00:09.000000Z"),
            ("early", None, "2026-10-10T00:00:01.000000Z"),
            ("pr-7", Some("pr-7"), "2026-10-10T00:00:05.000000Z"),
        ] {
            store
                .deliver(&event("t1", id, "approval", correlation, at), 10, EPOCH)
                .await
                .unwrap();
        }
        let now = "2026-10-10T00:01:00.000000Z";
        let a = store.consume("t1", "op_a", by_name("approval"), now).await.unwrap().unwrap();
        assert_eq!(a.event_id, "early", "oldest first");
        assert_eq!(a.consumed_by.as_deref(), Some("op_a"));
        // The same wait asking again gets the same event, not a second one.
        let again = store.consume("t1", "op_a", by_name("approval"), now).await.unwrap().unwrap();
        assert_eq!(again.event_id, "early");
        // A correlated wait takes only its own event.
        let correlated = WaitEventMatch {
            event_name: "approval",
            correlation: Some("pr-7"),
            received_before: None,
        };
        let c = store.consume("t1", "op_c", correlated, now).await.unwrap().unwrap();
        assert_eq!(c.event_id, "pr-7");
        let b = store.consume("t1", "op_b", by_name("approval"), now).await.unwrap().unwrap();
        assert_eq!(b.event_id, "late");
        // Nothing left for a fourth wait, and none for another name.
        assert!(store.consume("t1", "op_d", by_name("approval"), now).await.unwrap().is_none());
        assert!(store.consume("t1", "op_e", by_name("other"), now).await.unwrap().is_none());
        assert_eq!(
            store.consumed_by("t1", "op_b").await.unwrap().map(|row| row.event_id),
            Some("late".to_string())
        );
    }

    #[tokio::test]
    async fn a_timed_wait_ignores_events_received_after_it_gave_up() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        store
            .deliver(
                &event("t1", "late", "x", None, "2026-10-10T00:00:09.000000Z"),
                10,
                EPOCH,
            )
            .await
            .unwrap();
        let before_expiry = WaitEventMatch {
            event_name: "x",
            correlation: None,
            received_before: Some("2026-10-10T00:00:05.000000Z"),
        };
        assert!(store.consume("t1", "op_a", before_expiry, "t").await.unwrap().is_none());
        assert!(store.get("t1", "late").await.unwrap().unwrap().consumed_by.is_none());
        store
            .deliver(
                &event("t1", "early", "x", None, "2026-10-10T00:00:01.000000Z"),
                10,
                EPOCH,
            )
            .await
            .unwrap();
        let consumed = store.consume("t1", "op_a", before_expiry, "t").await.unwrap().unwrap();
        assert_eq!(consumed.event_id, "early");
    }

    #[tokio::test]
    async fn the_database_refuses_a_second_event_for_one_wait() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        for id in ["e1", "e2"] {
            store
                .deliver(
                    &event("t1", id, "x", None, "2026-10-10T00:00:01.000000Z"),
                    10,
                    EPOCH,
                )
                .await
                .unwrap();
        }
        store.consume("t1", "op_a", by_name("x"), "t").await.unwrap();
        let refused = sqlx::query(
            "UPDATE task_wait_events SET consumed_by_operation = 'op_a' WHERE event_id = 'e2'",
        )
        .execute(db.pool())
        .await;
        assert!(
            refused.is_err(),
            "the consumer index must refuse a second event"
        );
    }

    #[tokio::test]
    async fn rows_are_tenant_scoped_and_bound_to_their_organizations_task() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        store
            .deliver(
                &event("t1", "e1", "x", None, "2026-10-10T00:00:01.000000Z"),
                10,
                EPOCH,
            )
            .await
            .unwrap();
        let other = TenantContext::new(
            TenantId::new("11111111-1111-1111-1111-111111111111").expect("tenant id"),
        );
        let foreign = TaskWaitEventStore::new(&db, &other);
        assert!(foreign.list("t1").await.unwrap().is_empty());
        assert!(foreign.get("t1", "e1").await.unwrap().is_none());
        assert!(
            foreign.consume("t1", "op_x", by_name("x"), "t").await.unwrap().is_none(),
            "another organization consumes nothing"
        );
        assert!(
            foreign
                .deliver(
                    &event("t1", "planted", "x", None, "2026-10-10T00:00:02.000000Z"),
                    10,
                    EPOCH
                )
                .await
                .is_err(),
            "the (task, organization) reference must refuse a foreign task"
        );
    }

    #[test]
    fn timestamps_order_lexically_as_instants() {
        use chrono::TimeZone;
        let earlier = chrono::Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        let later = earlier + chrono::Duration::microseconds(1);
        let (a, b) = (wait_event_timestamp(earlier), wait_event_timestamp(later));
        assert_eq!(a, "2026-01-02T03:04:05.000000Z");
        assert!(a < b);
    }

    /// Insert an event wait's operation row with its registration, as the
    /// operation store records one.
    async fn register(
        db: &crate::Database,
        task_id: &str,
        operation_id: &str,
        status: &str,
        registration: crate::WaitRegistration,
    ) {
        let tenant = TenantContext::default();
        let row = crate::TaskOperationRow {
            task_id: task_id.into(),
            operation_id: operation_id.into(),
            run_id: None,
            definition_revision: None,
            key: operation_id.into(),
            status: status.into(),
            revision: 1,
            claim: None,
            session_id: None,
            document: "{}".into(),
            created_at: registration.registered_at.clone(),
            updated_at: registration.registered_at.clone(),
            wait: Some(registration),
        };
        assert_eq!(
            crate::TaskOperationStore::new(db, &tenant).insert(&row, 64).await.unwrap(),
            crate::InsertOutcome::Inserted
        );
    }

    fn registration(
        event_name: &str,
        correlation: Option<&str>,
        at: &str,
        horizon: Option<&str>,
    ) -> crate::WaitRegistration {
        crate::WaitRegistration {
            event_name: event_name.into(),
            correlation: correlation.map(str::to_string),
            registered_at: at.into(),
            received_before: horizon.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn an_event_goes_to_the_earliest_registered_wait_whichever_asks_first() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        register(
            &db,
            "t1",
            "op_first",
            "running",
            registration("approval", None, "2026-10-10T00:00:01.000000Z", None),
        )
        .await;
        register(
            &db,
            "t1",
            "op_second",
            "running",
            registration("approval", None, "2026-10-10T00:00:02.000000Z", None),
        )
        .await;
        store
            .deliver(
                &event("t1", "e1", "approval", None, "2026-10-10T00:00:03.000000Z"),
                10,
                EPOCH,
            )
            .await
            .unwrap();
        // The later registration asks first: the one event is owed to the
        // earlier wait, so it takes nothing — and says so at once, without
        // spinning on the event it may not take.
        assert!(
            store
                .consume(
                    "t1",
                    "op_second",
                    by_name("approval"),
                    "2026-10-10T00:00:04.000000Z"
                )
                .await
                .unwrap()
                .is_none()
        );
        let first = store
            .consume(
                "t1",
                "op_first",
                by_name("approval"),
                "2026-10-10T00:00:05.000000Z",
            )
            .await
            .unwrap()
            .expect("the first registration takes the event");
        assert_eq!(first.event_id, "e1");
        // The next event is the second wait's.
        store
            .deliver(
                &event("t1", "e2", "approval", None, "2026-10-10T00:00:06.000000Z"),
                10,
                EPOCH,
            )
            .await
            .unwrap();
        let second = store
            .consume(
                "t1",
                "op_second",
                by_name("approval"),
                "2026-10-10T00:00:07.000000Z",
            )
            .await
            .unwrap()
            .expect("the second registration takes the next event");
        assert_eq!(second.event_id, "e2");
    }

    /// `holder` names the wait a later wait's reader must bring forward: the
    /// earliest-registered wait that could take the oldest event the later
    /// one may not take yet — skipping an earlier wait that could not take
    /// it, and none once the holder has been served or has settled.
    #[tokio::test]
    async fn the_holder_is_the_earliest_registered_wait_that_could_take_the_held_event() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        let at = |second: u32| format!("2026-10-10T00:00:{second:02}.000000Z");
        // Registered first, but correlated elsewhere: it holds nothing back.
        register(
            &db,
            "t1",
            "op_a_keyed",
            "running",
            registration("approval", Some("pr-9"), &at(1), None),
        )
        .await;
        for (n, id) in ["op_b", "op_c", "op_d"].iter().enumerate() {
            let second = u32::try_from(n).expect("small") + 2;
            register(
                &db,
                "t1",
                id,
                "running",
                registration("approval", None, &at(second), None),
            )
            .await;
        }
        let holder = |id: &'static str| {
            let store = &store;
            async move { store.holder("t1", id, by_name("approval")).await.unwrap() }
        };
        // No event: nothing is held back.
        assert_eq!(holder("op_d").await, None);
        store
            .deliver(&event("t1", "e1", "approval", None, &at(10)), 10, EPOCH)
            .await
            .unwrap();
        assert_eq!(holder("op_d").await.as_deref(), Some("op_b"));
        assert_eq!(holder("op_c").await.as_deref(), Some("op_b"));
        // The holder itself may take the event; nothing holds it back.
        assert_eq!(holder("op_b").await, None);
        assert_eq!(
            store
                .consume("t1", "op_b", by_name("approval"), &at(11))
                .await
                .unwrap()
                .map(|row| row.event_id)
                .as_deref(),
            Some("e1")
        );
        // Served: with no unconsumed event left, nobody holds anything back.
        assert_eq!(holder("op_d").await, None);
        store
            .deliver(&event("t1", "e2", "approval", None, &at(12)), 10, EPOCH)
            .await
            .unwrap();
        assert_eq!(holder("op_d").await.as_deref(), Some("op_c"));
        // A holder that settles (here: gives up) stops holding.
        sqlx::query("UPDATE task_operations SET status = 'failed' WHERE operation_id = 'op_c'")
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(holder("op_d").await, None);
        assert_eq!(
            store
                .consume("t1", "op_d", by_name("approval"), &at(13))
                .await
                .unwrap()
                .map(|row| row.event_id)
                .as_deref(),
            Some("e2")
        );
    }

    #[tokio::test]
    async fn only_an_unsettled_unserved_wait_that_could_take_the_event_holds_it_back() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskWaitEventStore::new(&db, &tenant);
        let at = |second: u32| format!("2026-10-10T00:00:{second:02}.000000Z");
        // Registered before the asking wait, but none of them may take the
        // event: settled, correlated elsewhere, another event name, and one
        // whose timeout horizon ended before the event arrived.
        register(
            &db,
            "t1",
            "op_a_settled",
            "failed",
            registration("approval", None, &at(1), None),
        )
        .await;
        register(
            &db,
            "t1",
            "op_b_other_key",
            "running",
            registration("approval", Some("pr-9"), &at(2), None),
        )
        .await;
        register(
            &db,
            "t1",
            "op_c_other_name",
            "running",
            registration("deploy", None, &at(3), None),
        )
        .await;
        register(
            &db,
            "t1",
            "op_d_gave_up",
            "running",
            registration("approval", None, &at(4), Some(&at(5))),
        )
        .await;
        // The asking wait, correlated on pr-7.
        register(
            &db,
            "t1",
            "op_e_asking",
            "running",
            registration("approval", Some("pr-7"), &at(6), None),
        )
        .await;
        store
            .deliver(
                &event("t1", "e1", "approval", Some("pr-7"), &at(8)),
                10,
                EPOCH,
            )
            .await
            .unwrap();
        let matching = WaitEventMatch {
            event_name: "approval",
            correlation: Some("pr-7"),
            received_before: None,
        };
        let taken = store
            .consume("t1", "op_e_asking", matching, &at(9))
            .await
            .unwrap()
            .expect("nobody registered earlier could take it");
        assert_eq!(taken.event_id, "e1");

        // An earlier unsettled wait that already holds an event holds nothing
        // else back either.
        register(
            &db,
            "t1",
            "op_f_served",
            "running",
            registration("deploy", None, &at(10), None),
        )
        .await;
        register(
            &db,
            "t1",
            "op_g_next",
            "running",
            registration("deploy", None, &at(11), None),
        )
        .await;
        store
            .deliver(&event("t1", "d1", "deploy", None, &at(12)), 10, EPOCH)
            .await
            .unwrap();
        store
            .deliver(&event("t1", "d2", "deploy", None, &at(13)), 10, EPOCH)
            .await
            .unwrap();
        // `op_c_other_name` (registered at 3) is first in line for deploy.
        assert_eq!(
            store
                .consume("t1", "op_c_other_name", by_name("deploy"), &at(14))
                .await
                .unwrap()
                .map(|row| row.event_id),
            Some("d1".to_string())
        );
        assert_eq!(
            store
                .consume("t1", "op_f_served", by_name("deploy"), &at(15))
                .await
                .unwrap()
                .map(|row| row.event_id),
            Some("d2".to_string())
        );
        // `op_g_next` waits for a third event: both earlier waits are served.
        assert!(
            store
                .consume("t1", "op_g_next", by_name("deploy"), &at(16))
                .await
                .unwrap()
                .is_none()
        );
        store
            .deliver(&event("t1", "d3", "deploy", None, &at(17)), 10, EPOCH)
            .await
            .unwrap();
        assert_eq!(
            store
                .consume("t1", "op_g_next", by_name("deploy"), &at(18))
                .await
                .unwrap()
                .map(|row| row.event_id),
            Some("d3".to_string())
        );
    }

    /// Every statement names the organization, so another organization's
    /// store finds nothing to take even where no signed tenant floor backs it
    /// (local SQLite).
    #[tokio::test]
    async fn a_store_of_another_organization_takes_nothing() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let other = TenantContext::new(
            TenantId::new("11111111-1111-1111-1111-111111111111").expect("tenant id"),
        );
        TaskWaitEventStore::new(&db, &tenant)
            .deliver(
                &event("t1", "e1", "approval", None, "2026-10-10T00:00:01.000000Z"),
                10,
                EPOCH,
            )
            .await
            .unwrap();
        assert!(
            TaskWaitEventStore::new(&db, &other)
                .consume(
                    "t1",
                    "op_a",
                    by_name("approval"),
                    "2026-10-10T00:00:02.000000Z"
                )
                .await
                .unwrap()
                .is_none()
        );
        let taken = TaskWaitEventStore::new(&db, &tenant)
            .consume(
                "t1",
                "op_a",
                by_name("approval"),
                "2026-10-10T00:00:03.000000Z",
            )
            .await
            .unwrap()
            .expect("the owning organization's store takes it");
        assert_eq!(taken.consumed_by.as_deref(), Some("op_a"));
    }
}
