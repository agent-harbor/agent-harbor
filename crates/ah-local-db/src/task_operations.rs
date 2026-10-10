// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable task operations — the storage half of `specs/Graph-Workflows.md`
//! §"Shared operation API" (milestone GW1).
//!
//! An operation is work a program or a graph asks the server to run exactly
//! once per stable key. The REST server owns its meaning (the wire record, the
//! event log, settlement and recovery); this store owns the guarantees
//! that have to hold across every replica of an active-active fleet, and that
//! only the database can give (`specs/State-Persistence.md`: the database is
//! the one source of truth all replicas read and write):
//!
//! - **One row per key.** [`TaskOperationStore::insert`] is a
//!   uniqueness-enforced insert: the primary key carries the server-derived
//!   operation id and a second unique key states the same identity in its
//!   parts (task, `scope.runId`, `scope.definitionRevision`, key). Of two
//!   replicas recording one key, exactly one inserts; the other reads the
//!   winner's row back.
//! - **No lost update.** [`TaskOperationStore::compare_and_swap`] writes only
//!   when the row still has the revision the writer read. Claiming a dispatch
//!   attempt is such a write, so two replicas can never both believe they own
//!   one attempt (`specs/Durable-Execution-State-and-HA.md`: no two replicas
//!   act on the same effect).
//! - **One operation per session.** The session an operation is bound to as
//!   its execution is the `bound_session_id` column, under a unique index, so
//!   two operations can never both bind one session — not even two adopting
//!   creates racing on two replicas ([`InsertOutcome::SessionBound`]).
//! - **A bounded task.** The per-task operation limit is a predicate of the
//!   insert, and on PostgreSQL the inserts of one task are serialized by a
//!   transaction-scoped advisory lock, so concurrent creates cannot overshoot
//!   it under READ COMMITTED.
//!
//! The row carries the dispatch claim in its own columns
//! ([`DispatchClaim`]) so the claim is visible to an operator and to recovery
//! without parsing the document, the bound session in its own column for the
//! uniqueness above, and the record plus event log as an opaque JSON
//! `document` the server serializes.
//!
//! Every statement of [`TaskOperationStore`] runs in a tenant transaction opened by
//! [`crate::Database::begin_tenant_tx`]. On hosted PostgreSQL that transaction
//! carries the signed org context, so the forced `ah_tenant_isolation` policy
//! on `task_operations` binds each statement to the organization in the
//! database, not only in the `WHERE` clause; local SQLite gets an ordinary
//! transaction. The one read outside it is the orphan sweep's
//! ([`TaskOperationSweepReader`]), which runs as the product background login
//! and sees only what its own named policy admits.

use sqlx::{Any, Row};

use crate::dialect::portable_conn;

/// The columns every read selects, in the order [`TaskOperationStore::map_row`]
/// reads them.
const SELECT_COLUMNS: &str = "task_id, operation_id, run_id, definition_revision, \
     operation_key, status, revision, claim_attempt, claim_owner, claim_deadline, \
     bound_session_id, document, created_at, updated_at";

/// The advisory-lock namespace that serializes one task's operation inserts on
/// PostgreSQL (see [`TaskOperationStore::insert`]). Distinct from every other
/// advisory-lock namespace in the schema, so the hashed keys of different
/// subsystems do not contend by construction (only by a 64-bit collision).
const INSERT_LOCK_NAMESPACE: &str = "ah.task_operations.insert:";

/// A dispatch attempt a replica has claimed and not yet recorded the outcome of.
///
/// The claim is what makes "create the session" safe to repeat: it is written
/// (by compare-and-swap) before the session exists, it names the replica that
/// holds it, and it is honoured only until `deadline`. A claim past its
/// deadline belongs to a replica that stopped or stalled, and another replica
/// may take it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchClaim {
    /// The attempt number the claimed dispatch will label its session with.
    pub attempt: u32,
    /// The replica (server instance) holding the claim.
    pub owner: String,
    /// RFC 3339 instant after which the claim may be taken over.
    pub deadline: String,
}

/// One stored operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOperationRow {
    pub task_id: String,
    /// The server-derived operation id (`op_…`).
    pub operation_id: String,
    /// `scope.runId`, if the scope names one.
    pub run_id: Option<String>,
    /// `scope.definitionRevision`, if the scope names one.
    pub definition_revision: Option<String>,
    /// The caller-chosen stable key.
    pub key: String,
    /// The operation status, duplicated out of the document for filtering.
    pub status: String,
    /// The compare-and-swap token; equal to the document's record revision.
    pub revision: i64,
    /// The in-flight dispatch claim, if any.
    pub claim: Option<DispatchClaim>,
    /// The session bound as the operation's execution, if any. At most one
    /// operation of an organization binds a given session; a write that would
    /// bind it a second time is refused by the database.
    pub session_id: Option<String>,
    /// The operation's record and event log, as the server serializes them.
    pub document: String,
    pub created_at: String,
    pub updated_at: String,
}

/// What [`TaskOperationStore::insert`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertOutcome {
    /// The row was recorded; the caller owns the new operation.
    Inserted,
    /// A row with the same identity already exists (another request, possibly
    /// on another replica, recorded it first). It is returned as stored.
    Exists(Box<TaskOperationRow>),
    /// The row binds a session another operation of the organization already
    /// binds; nothing was recorded. That operation is returned as stored.
    SessionBound(Box<TaskOperationRow>),
    /// The task already holds `limit` operations; nothing was recorded.
    LimitReached,
}

/// Filters for [`TaskOperationStore::list`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskOperationFilter {
    /// Only operations whose scope names this run.
    pub run_id: Option<String>,
    /// Only operations in this status.
    pub status: Option<String>,
}

/// One organization's view of the durable task operations.
pub struct TaskOperationStore<'a> {
    database: &'a crate::Database,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> TaskOperationStore<'a> {
    /// A store scoped to `tenant`'s organization.
    pub fn new(database: &'a crate::Database, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { database, tenant }
    }

    fn org(&self) -> &str {
        self.tenant.org_id().as_str()
    }

    async fn begin(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        self.database.begin_tenant_tx(self.org()).await
    }

    /// The placeholder for the organization id: `task_operations.org_id` has
    /// the type of `tasks.org_id` (the composite foreign key requires it),
    /// which is `uuid` on PostgreSQL and `TEXT` on SQLite.
    fn org_param(conn: &mut sqlx::AnyConnection) -> &'static str {
        if crate::db_time::conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        }
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<TaskOperationRow> {
        let non_empty = |value: String| (!value.is_empty()).then_some(value);
        let claim_attempt: Option<i64> = row.try_get("claim_attempt")?;
        let claim_owner: Option<String> = row.try_get("claim_owner")?;
        let claim_deadline: Option<String> = row.try_get("claim_deadline")?;
        // The three claim columns are written together; a row with only some
        // of them is not a claim this store wrote, and acting on half a claim
        // could start a second session.
        let claim = match (claim_attempt, claim_owner, claim_deadline) {
            (Some(attempt), Some(owner), Some(deadline)) => Some(DispatchClaim {
                attempt: u32::try_from(attempt).map_err(|_| {
                    crate::Error::generic(format!(
                        "task operation claim attempt {attempt} is out of range"
                    ))
                })?,
                owner,
                deadline,
            }),
            (None, None, None) => None,
            _ => {
                return Err(crate::Error::generic(
                    "task operation row carries a partial dispatch claim",
                ));
            }
        };
        Ok(TaskOperationRow {
            task_id: row.try_get("task_id")?,
            operation_id: row.try_get("operation_id")?,
            run_id: non_empty(row.try_get("run_id")?),
            definition_revision: non_empty(row.try_get("definition_revision")?),
            key: row.try_get("operation_key")?,
            status: row.try_get("status")?,
            revision: row.try_get("revision")?,
            claim,
            session_id: row.try_get("bound_session_id")?,
            document: row.try_get("document")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
        operation_id: &str,
    ) -> crate::Result<Option<TaskOperationRow>> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM task_operations \
                 WHERE org_id = {org} AND task_id = ? AND operation_id = ?"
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

    /// The row with the same identity in its PARTS — (task, run, definition
    /// revision, key) — which is what a lost insert collided with when the
    /// derived id is the same, and the only way to find it if it is not.
    async fn get_by_identity_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        row: &TaskOperationRow,
    ) -> crate::Result<Option<TaskOperationRow>> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM task_operations \
                 WHERE org_id = {org} AND task_id = ? AND run_id = ? \
                   AND definition_revision = ? AND operation_key = ?"
            ),
        );
        let found = sqlx::query(&sql)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(row.run_id.as_deref().unwrap_or(""))
            .bind(row.definition_revision.as_deref().unwrap_or(""))
            .bind(&row.key)
            .fetch_optional(&mut *conn)
            .await?;
        found.as_ref().map(Self::map_row).transpose()
    }

    /// The operation of this organization bound to `session_id`, if any.
    async fn get_by_session_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> crate::Result<Option<TaskOperationRow>> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM task_operations \
                 WHERE org_id = {org} AND bound_session_id = ?"
            ),
        );
        let found = sqlx::query(&sql)
            .bind(self.org())
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await?;
        found.as_ref().map(Self::map_row).transpose()
    }

    /// Serialize this transaction with every other insert into `task_id`'s
    /// operations, until it commits or rolls back.
    ///
    /// * PostgreSQL: a transaction-scoped advisory lock keyed by the
    ///   organization and task. Under READ COMMITTED two concurrent inserts
    ///   would otherwise each evaluate the limit's `COUNT(*)` against a
    ///   snapshot that excludes the other's uncommitted row, and both insert
    ///   at `limit - 1`. The insert that follows the lock is a NEW statement,
    ///   so its snapshot includes every row the previous holder committed.
    ///   An advisory lock rather than `SELECT … FOR UPDATE` on the task row
    ///   because the latter needs UPDATE on `tasks`, which the operation
    ///   store's correctness should not depend on the request role holding
    ///   (the same choice `PolicyDecisionLogStore::lock_chain_on` makes).
    /// * SQLite: nothing. The insert is the transaction's first statement and
    ///   SQLite admits one writer at a time, so the count and the insert are
    ///   already one atomic step. Adding a read before it would make the
    ///   transaction read-first, which a concurrent writer turns into
    ///   SQLITE_BUSY_SNAPSHOT (see `TaskStore::update`).
    async fn serialize_task_inserts(
        &self,
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
    ) -> crate::Result<()> {
        if crate::db_time::conn_is_postgres(conn) {
            sqlx::query(
                "SELECT pg_catalog.pg_advisory_xact_lock( \
                   pg_catalog.hashtextextended($1, 0))",
            )
            .bind(format!("{INSERT_LOCK_NAMESPACE}{}:{task_id}", self.org()))
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    /// Record a NEW operation, unless one with the same identity exists, the
    /// row binds a session another operation already binds, or the task
    /// already holds `limit` operations.
    ///
    /// The insert is the statement that decides: `ON CONFLICT DO NOTHING`
    /// against every unique key (identity, derived id, bound session) makes it
    /// exclusive across replicas, and the limit is a predicate of the same
    /// statement, so a burst of creates cannot overshoot it by reading a count
    /// first. On PostgreSQL the inserts of one task additionally serialize on
    /// an advisory lock ([`Self::serialize_task_inserts`]), without which READ
    /// COMMITTED would let concurrent inserts each count the others out. A
    /// conflict is reported with the row that won, read in the same
    /// transaction.
    pub async fn insert(
        &self,
        row: &TaskOperationRow,
        limit: usize,
    ) -> crate::Result<InsertOutcome> {
        let limit = i64::try_from(limit)
            .map_err(|_| crate::Error::generic("task operation limit is out of range"))?;
        let mut tx = self.begin().await?;
        self.serialize_task_inserts(tx.as_mut(), &row.task_id).await?;
        // On SQLite the write is the transaction's first statement: a deferred
        // SQLite transaction that reads first and then promotes itself to a
        // writer fails with SQLITE_BUSY_SNAPSHOT under a concurrent writer,
        // which busy_timeout cannot wait out (see `TaskStore::update`).
        let org = Self::org_param(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO task_operations (\
                     org_id, task_id, operation_id, run_id, definition_revision, operation_key, \
                     status, revision, claim_attempt, claim_owner, claim_deadline, \
                     bound_session_id, document, created_at, updated_at) \
                 SELECT {org}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ? \
                 WHERE (SELECT COUNT(*) FROM task_operations \
                        WHERE org_id = {org} AND task_id = ?) < ? \
                 ON CONFLICT DO NOTHING"
            ),
        );
        let claim = row.claim.as_ref();
        let inserted = sqlx::query(&sql)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(&row.operation_id)
            .bind(row.run_id.as_deref().unwrap_or(""))
            .bind(row.definition_revision.as_deref().unwrap_or(""))
            .bind(&row.key)
            .bind(&row.status)
            .bind(row.revision)
            .bind(claim.map(|claim| i64::from(claim.attempt)))
            .bind(claim.map(|claim| claim.owner.as_str()))
            .bind(claim.map(|claim| claim.deadline.as_str()))
            .bind(row.session_id.as_deref())
            .bind(&row.document)
            .bind(&row.created_at)
            .bind(&row.updated_at)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(limit)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        let outcome = if inserted == 1 {
            InsertOutcome::Inserted
        } else if let Some(existing) =
            self.get_by_identity_on(tx.as_mut(), row).await?.map(Box::new)
        {
            InsertOutcome::Exists(existing)
        } else if let Some(existing) =
            self.get_on(tx.as_mut(), &row.task_id, &row.operation_id).await?.map(Box::new)
        {
            InsertOutcome::Exists(existing)
        } else if let Some(holder) = match row.session_id.as_deref() {
            Some(session_id) => self.get_by_session_on(tx.as_mut(), session_id).await?,
            None => None,
        } {
            InsertOutcome::SessionBound(Box::new(holder))
        } else {
            InsertOutcome::LimitReached
        };
        tx.commit().await?;
        Ok(outcome)
    }

    /// One operation of a task.
    pub async fn get(
        &self,
        task_id: &str,
        operation_id: &str,
    ) -> crate::Result<Option<TaskOperationRow>> {
        let mut tx = self.begin().await?;
        let row = self.get_on(tx.as_mut(), task_id, operation_id).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// A task's operations, in operation-id order.
    pub async fn list(
        &self,
        task_id: &str,
        filter: &TaskOperationFilter,
    ) -> crate::Result<Vec<TaskOperationRow>> {
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let mut sql = format!(
            "SELECT {SELECT_COLUMNS} FROM task_operations WHERE org_id = {org} AND task_id = ?"
        );
        if filter.run_id.is_some() {
            sql.push_str(" AND run_id = ?");
        }
        if filter.status.is_some() {
            sql.push_str(" AND status = ?");
        }
        sql.push_str(" ORDER BY operation_id");
        let sql = portable_conn(tx.as_mut(), &sql);
        let mut query = sqlx::query(&sql).bind(self.org()).bind(task_id);
        if let Some(run_id) = filter.run_id.as_deref() {
            query = query.bind(run_id);
        }
        if let Some(status) = filter.status.as_deref() {
            query = query.bind(status);
        }
        let rows = query.fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// Replace a stored operation, but only if it still has
    /// `expected_revision`.
    ///
    /// Returns `false` — and writes nothing — when another writer got there
    /// first; the caller re-reads and decides again from what that writer did.
    /// The new row must advance the revision, so a successful swap is always
    /// visible to the next compare. A row that would bind a session another
    /// operation already binds is refused by the database's unique index and
    /// surfaces as an error: the server binds only sessions it created for the
    /// operation or admitted at insert ([`Self::insert`]), so reaching it means
    /// an invariant broke, not that a race was lost.
    pub async fn compare_and_swap(
        &self,
        row: &TaskOperationRow,
        expected_revision: i64,
    ) -> crate::Result<bool> {
        if row.revision <= expected_revision {
            return Err(crate::Error::generic(format!(
                "task operation {} must advance its revision past {expected_revision} (got {})",
                row.operation_id, row.revision
            )));
        }
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE task_operations \
                 SET status = ?, revision = ?, claim_attempt = ?, claim_owner = ?, \
                     claim_deadline = ?, bound_session_id = ?, document = ?, updated_at = ? \
                 WHERE org_id = {org} AND task_id = ? AND operation_id = ? AND revision = ?"
            ),
        );
        let claim = row.claim.as_ref();
        let updated = sqlx::query(&sql)
            .bind(&row.status)
            .bind(row.revision)
            .bind(claim.map(|claim| i64::from(claim.attempt)))
            .bind(claim.map(|claim| claim.owner.as_str()))
            .bind(claim.map(|claim| claim.deadline.as_str()))
            .bind(row.session_id.as_deref())
            .bind(&row.document)
            .bind(&row.updated_at)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(&row.operation_id)
            .bind(expected_revision)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(updated == 1)
    }
}

/// The policy through which the hosted product background login
/// (`ah_session_delivery_worker`) reads `task_operations`: SELECT only, and
/// only rows matching [`HOSTED_SWEEP_POLICY_PREDICATE`]. `ah-migrate` creates
/// it and the real-hosted boot refuses to start unless it is exactly this.
pub const HOSTED_SWEEP_POLICY: &str = "ah_session_delivery_worker";

/// The predicate of [`HOSTED_SWEEP_POLICY`]: operations past `pending`. The
/// orphan sweep acts only on those — a labelled session of a `pending`
/// operation may be the one recovery is about to bind — so the background
/// login sees nothing else.
pub const HOSTED_SWEEP_POLICY_PREDICATE: &str = "status <> 'pending'";

/// The orphan sweep's read of `task_operations`, through the product
/// background login rather than a signed tenant transaction.
///
/// The sweep is tenant-global background work: it starts from every live
/// session carrying an operation label, across organizations, so it cannot
/// sign as any one organization the way request handlers do. On hosted
/// PostgreSQL it reads as `ah_session_delivery_worker`, which may SELECT only
/// settled-or-running operations ([`HOSTED_SWEEP_POLICY`]); every query still
/// names the organization the session belongs to, so a session resolves only
/// to an operation of its own organization. On local SQLite the background
/// database is the server's own.
pub struct TaskOperationSweepReader<'a> {
    database: &'a crate::Database,
}

/// A session the orphan sweep considers: not ended according to its row, and
/// carrying the label it looks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelledSession {
    pub session_id: String,
    /// The session's organization.
    pub org_id: String,
    /// The value of the label the sweep asked for.
    pub label_value: String,
}

/// `sessions.status` values that end a session (the stored spellings of
/// `SessionStatus::is_terminal` in the REST contract).
const TERMINAL_SESSION_STATUSES: &str =
    "'stopped', 'completed', 'failed', 'cancelled', 'finished', 'reclaimed'";

impl<'a> TaskOperationSweepReader<'a> {
    /// A reader over the background database.
    pub fn new(database: &'a crate::Database) -> Self {
        Self { database }
    }

    /// Every session, of every organization, whose row has not ended and whose
    /// launch parameters carry `label`, with that label's value.
    ///
    /// A session's labels live in its `task_launch_params` row as a JSON
    /// object. The `LIKE` on the serialized key only narrows the scan; each
    /// candidate's labels are parsed and kept only if the key really is a
    /// label (not text inside some other label's value). The row status is a
    /// pre-filter too: a stop is recorded as a status EVENT, which the row can
    /// lag, so the caller still reads the event log before acting.
    ///
    /// On hosted PostgreSQL this runs as the product background login, which
    /// reads `sessions` and `task_launch_params` across organizations through
    /// the platform worker authority it inherits; the organization comes
    /// back with each session, so everything decided afterwards is decided
    /// within that organization.
    pub async fn live_sessions_labelled(&self, label: &str) -> crate::Result<Vec<LabelledSession>> {
        let pattern = format!(
            "%{}%",
            serde_json::to_string(label)
                .map_err(|err| crate::Error::generic(format!("label {label}: {err}")))?
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let mut conn = self.database.pool().acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT s.id AS session_id, CAST(s.org_id AS TEXT) AS org_id, l.labels AS labels \
                 FROM sessions s \
                 JOIN task_launch_params l ON l.session_id = s.id \
                 WHERE l.labels LIKE ? ESCAPE '\\' \
                   AND s.status NOT IN ({TERMINAL_SESSION_STATUSES}) \
                 ORDER BY s.id"
            ),
        );
        let rows = sqlx::query(&sql).bind(pattern).fetch_all(&mut *conn).await?;
        let mut sessions = Vec::with_capacity(rows.len());
        for row in &rows {
            let session_id: String = row.try_get("session_id")?;
            let org_id: Option<String> = row.try_get("org_id")?;
            let labels: Option<String> = row.try_get("labels")?;
            let (Some(org_id), Some(labels)) = (org_id, labels) else {
                continue;
            };
            // A malformed label set is not one the server wrote; it cannot
            // name an operation, so it is not a candidate.
            let Ok(labels) =
                serde_json::from_str::<std::collections::HashMap<String, String>>(&labels)
            else {
                continue;
            };
            if let Some(label_value) = labels.get(label) {
                sessions.push(LabelledSession {
                    session_id,
                    org_id,
                    label_value: label_value.clone(),
                });
            }
        }
        // Several launch rows for one session would list it twice.
        sessions.dedup_by(|later, earlier| later.session_id == earlier.session_id);
        Ok(sessions)
    }

    /// Operation `operation_id` of organization `org_id`, if it has moved
    /// past `pending`. A pending operation, like a missing one, is `None`:
    /// the sweep has nothing to decide about either.
    ///
    /// Operation ids are derived from their task, so at most one task holds
    /// one; two rows mean the store was written by something else, and are an
    /// error rather than a guess.
    pub async fn find_past_pending(
        &self,
        org_id: &str,
        operation_id: &str,
    ) -> crate::Result<Option<TaskOperationRow>> {
        let mut conn = self.database.pool().acquire().await?;
        let org = TaskOperationStore::org_param(&mut conn);
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM task_operations \
                 WHERE org_id = {org} AND operation_id = ? \
                   AND {HOSTED_SWEEP_POLICY_PREDICATE} \
                 ORDER BY task_id LIMIT 2"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(operation_id).fetch_all(&mut *conn).await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => TaskOperationStore::map_row(row).map(Some),
            _ => Err(crate::Error::generic(format!(
                "task operation id {operation_id} names operations of more than one task"
            ))),
        }
    }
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

    fn row(task_id: &str, id: &str, key: &str, run: Option<&str>) -> TaskOperationRow {
        TaskOperationRow {
            task_id: task_id.into(),
            operation_id: id.into(),
            run_id: run.map(str::to_string),
            definition_revision: None,
            key: key.into(),
            status: "pending".into(),
            revision: 1,
            claim: None,
            session_id: None,
            document: "{}".into(),
            created_at: "t0".into(),
            updated_at: "t0".into(),
        }
    }

    #[tokio::test]
    async fn insert_is_exclusive_per_identity_and_returns_the_winner() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskOperationStore::new(&db, &tenant);
        let first = row("t1", "op_a", "k", None);
        assert_eq!(
            store.insert(&first, 10).await.unwrap(),
            InsertOutcome::Inserted
        );
        // Same derived id: the primary key decides.
        let mut again = first.clone();
        again.document = "{\"second\":true}".into();
        match store.insert(&again, 10).await.unwrap() {
            InsertOutcome::Exists(existing) => assert_eq!(*existing, first),
            other => panic!("expected the winner back, got {other:?}"),
        }
        // A different id for the same (task, scope, key): the parts decide.
        let renamed = row("t1", "op_other", "k", None);
        assert!(matches!(
            store.insert(&renamed, 10).await.unwrap(),
            InsertOutcome::Exists(existing) if existing.operation_id == "op_a"
        ));
        // The scope is identity: the same key in a run is new work.
        assert_eq!(
            store.insert(&row("t1", "op_b", "k", Some("run-2")), 10).await.unwrap(),
            InsertOutcome::Inserted
        );
    }

    #[tokio::test]
    async fn the_limit_is_part_of_the_insert() {
        let db = seeded(&["t1", "t2"]).await;
        let tenant = TenantContext::default();
        let store = TaskOperationStore::new(&db, &tenant);
        store.insert(&row("t1", "op_a", "a", None), 2).await.unwrap();
        store.insert(&row("t1", "op_b", "b", None), 2).await.unwrap();
        assert_eq!(
            store.insert(&row("t1", "op_c", "c", None), 2).await.unwrap(),
            InsertOutcome::LimitReached
        );
        // Another task's count is its own.
        assert_eq!(
            store.insert(&row("t2", "op_c", "c", None), 2).await.unwrap(),
            InsertOutcome::Inserted
        );
        assert!(store.get("t1", "op_c").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn compare_and_swap_refuses_a_stale_revision_and_round_trips_the_claim() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskOperationStore::new(&db, &tenant);
        let mut stored = row("t1", "op_a", "k", None);
        store.insert(&stored, 10).await.unwrap();
        stored.revision = 2;
        stored.claim = Some(DispatchClaim {
            attempt: 1,
            owner: "replica-a".into(),
            deadline: "2026-10-09T00:00:00Z".into(),
        });
        assert!(store.compare_and_swap(&stored, 1).await.unwrap());
        // A second writer that read revision 1 loses and writes nothing.
        let mut loser = stored.clone();
        loser.claim = Some(DispatchClaim {
            attempt: 1,
            owner: "replica-b".into(),
            deadline: "2026-10-09T00:00:00Z".into(),
        });
        assert!(!store.compare_and_swap(&loser, 1).await.unwrap());
        assert_eq!(store.get("t1", "op_a").await.unwrap(), Some(stored.clone()));
        // A swap must advance the revision.
        assert!(store.compare_and_swap(&stored, 2).await.is_err());
        stored.revision = 3;
        stored.claim = None;
        stored.status = "running".into();
        assert!(store.compare_and_swap(&stored, 2).await.unwrap());
        assert_eq!(store.get("t1", "op_a").await.unwrap(), Some(stored));
    }

    #[tokio::test]
    async fn list_filters_by_run_and_status_and_rows_are_tenant_scoped() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskOperationStore::new(&db, &tenant);
        store.insert(&row("t1", "op_b", "b", Some("run-1")), 10).await.unwrap();
        let mut running = row("t1", "op_a", "a", None);
        running.status = "running".into();
        store.insert(&running, 10).await.unwrap();
        let all = store.list("t1", &TaskOperationFilter::default()).await.unwrap();
        assert_eq!(
            all.iter().map(|row| row.operation_id.as_str()).collect::<Vec<_>>(),
            ["op_a", "op_b"]
        );
        let in_run = TaskOperationFilter {
            run_id: Some("run-1".into()),
            status: None,
        };
        assert_eq!(store.list("t1", &in_run).await.unwrap().len(), 1);
        let by_status = TaskOperationFilter {
            run_id: None,
            status: Some("running".into()),
        };
        assert_eq!(
            store.list("t1", &by_status).await.unwrap()[0].operation_id,
            "op_a"
        );

        let other = TenantContext::new(
            TenantId::new("11111111-1111-1111-1111-111111111111").expect("tenant id"),
        );
        let foreign = TaskOperationStore::new(&db, &other);
        assert!(foreign.get("t1", "op_a").await.unwrap().is_none());
        assert!(foreign.list("t1", &TaskOperationFilter::default()).await.unwrap().is_empty());
        assert!(
            !foreign
                .compare_and_swap(
                    &{
                        let mut r = running.clone();
                        r.revision = 2;
                        r
                    },
                    1
                )
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn an_operation_cannot_belong_to_another_organizations_task() {
        let db = seeded(&["t1"]).await;
        let other = TenantContext::new(
            TenantId::new("11111111-1111-1111-1111-111111111111").expect("tenant id"),
        );
        let foreign = TaskOperationStore::new(&db, &other);
        assert!(
            foreign.insert(&row("t1", "op_planted", "k", None), 10).await.is_err(),
            "the (task, organization) reference must refuse a foreign task"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_operations")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn a_partial_claim_is_refused_rather_than_acted_on() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskOperationStore::new(&db, &tenant);
        store.insert(&row("t1", "op_a", "k", None), 10).await.unwrap();
        sqlx::query("UPDATE task_operations SET claim_attempt = 1")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(store.get("t1", "op_a").await.is_err());
    }

    #[tokio::test]
    async fn a_session_is_bound_by_at_most_one_operation() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = TaskOperationStore::new(&db, &tenant);
        let mut first = row("t1", "op_a", "adopt/a", None);
        first.status = "running".into();
        first.session_id = Some("session-1".into());
        assert_eq!(
            store.insert(&first, 10).await.unwrap(),
            InsertOutcome::Inserted
        );

        // Another key binding the same session records nothing and names the
        // operation that holds the binding.
        let mut second = row("t1", "op_b", "adopt/b", None);
        second.status = "running".into();
        second.session_id = Some("session-1".into());
        match store.insert(&second, 10).await.unwrap() {
            InsertOutcome::SessionBound(holder) => assert_eq!(*holder, first),
            other => panic!("expected the binding holder back, got {other:?}"),
        }
        assert!(store.get("t1", "op_b").await.unwrap().is_none());

        // Unbound operations coexist freely, and a compare-and-swap that tries
        // to bind the held session is refused by the database, not applied.
        let unbound = row("t1", "op_c", "c", None);
        assert_eq!(
            store.insert(&unbound, 10).await.unwrap(),
            InsertOutcome::Inserted
        );
        assert_eq!(
            store.insert(&row("t1", "op_d", "d", None), 10).await.unwrap(),
            InsertOutcome::Inserted
        );
        let mut stealing = unbound.clone();
        stealing.revision = 2;
        stealing.session_id = Some("session-1".into());
        assert!(store.compare_and_swap(&stealing, 1).await.is_err());
        assert_eq!(
            store.get("t1", "op_c").await.unwrap(),
            Some(unbound.clone())
        );
        // Binding a free session through a swap round-trips the column.
        let mut binding = unbound;
        binding.revision = 2;
        binding.session_id = Some("session-2".into());
        assert!(store.compare_and_swap(&binding, 1).await.unwrap());
        assert_eq!(store.get("t1", "op_c").await.unwrap(), Some(binding));
    }

    #[tokio::test]
    async fn the_sweep_reader_sees_only_operations_past_pending_of_the_named_org() {
        let db = seeded(&["t1", "t2"]).await;
        let tenant = TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        let store = TaskOperationStore::new(&db, &tenant);
        let reader = TaskOperationSweepReader::new(&db);
        let mut running = row("t2", "op_a", "k", None);
        running.status = "running".into();
        running.session_id = Some("session-1".into());
        store.insert(&running, 10).await.unwrap();
        store.insert(&row("t1", "op_pending", "p", None), 10).await.unwrap();

        assert_eq!(
            reader.find_past_pending(&org, "op_a").await.unwrap(),
            Some(running.clone())
        );
        // A pending operation is nothing the sweep may decide about.
        assert!(reader.find_past_pending(&org, "op_pending").await.unwrap().is_none());
        assert!(reader.find_past_pending(&org, "op_missing").await.unwrap().is_none());
        // The organization is part of the lookup: a session of another
        // organization never resolves to this one's operation.
        assert!(
            reader
                .find_past_pending("11111111-1111-1111-1111-111111111111", "op_a")
                .await
                .unwrap()
                .is_none()
        );
        // An id two tasks claim was not written by this store; it is an error,
        // not a guess.
        let mut duplicate = row("t1", "op_a", "other-key", None);
        duplicate.status = "running".into();
        store.insert(&duplicate, 10).await.unwrap();
        assert!(reader.find_past_pending(&org, "op_a").await.is_err());
    }

    #[tokio::test]
    async fn the_sweep_finds_live_labelled_sessions_of_every_org() {
        let db = seeded(&["t1"]).await;
        let other_org = "11111111-1111-1111-1111-111111111111";
        sqlx::query("INSERT INTO tasks (id, prompt, org_id) VALUES ('t2', 'p', ?)")
            .bind(other_org)
            .execute(db.pool())
            .await
            .unwrap();
        let session = |id: &str, task: &str, org: &str, status: &str, labels: &str| {
            let (id, task, org, status, labels) = (
                id.to_string(),
                task.to_string(),
                org.to_string(),
                status.to_string(),
                labels.to_string(),
            );
            let pool = db.pool().clone();
            async move {
                sqlx::query(
                    "INSERT INTO sessions (id, task_id, org_id, status, started_at) \
                     VALUES (?, ?, ?, ?, 't0')",
                )
                .bind(&id)
                .bind(&task)
                .bind(&org)
                .bind(&status)
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO task_launch_params (org_id, session_id, prompt, labels, \
                       browser_automation) VALUES (?, ?, 'p', ?, 1)",
                )
                .bind(&org)
                .bind(&id)
                .bind(&labels)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        let default_org = crate::tenant::DEFAULT_TENANT_ID;
        session(
            "s-live",
            "t1",
            default_org,
            "running",
            r#"{"sdk.operation":"op_a"}"#,
        )
        .await;
        session(
            "s-other-org",
            "t2",
            other_org,
            "queued",
            r#"{"sdk.operation":"op_b"}"#,
        )
        .await;
        session(
            "s-ended",
            "t1",
            default_org,
            "completed",
            r#"{"sdk.operation":"op_a"}"#,
        )
        .await;
        session(
            "s-unlabelled",
            "t1",
            default_org,
            "running",
            r#"{"sdk.role":"reviewer"}"#,
        )
        .await;
        // The key appearing inside another label's VALUE is not the label.
        session(
            "s-lookalike",
            "t1",
            default_org,
            "running",
            r#"{"note":"\"sdk.operation\""}"#,
        )
        .await;
        session(
            "s-malformed",
            "t1",
            default_org,
            "running",
            r#"{"sdk.operation":"#,
        )
        .await;

        let found = TaskOperationSweepReader::new(&db)
            .live_sessions_labelled("sdk.operation")
            .await
            .unwrap();
        assert_eq!(
            found,
            vec![
                LabelledSession {
                    session_id: "s-live".into(),
                    org_id: default_org.into(),
                    label_value: "op_a".into(),
                },
                LabelledSession {
                    session_id: "s-other-org".into(),
                    org_id: other_org.into(),
                    label_value: "op_b".into(),
                },
            ]
        );
    }
}
