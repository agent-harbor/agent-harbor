// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable workflow-graph runs — the storage half of `specs/Graph-Workflows.md`
//! §"Lowering and durable execution" (milestone GW4).
//!
//! A run executes one pinned workflow definition on a task; the REST server
//! owns its meaning (the controller that lowers structured control into
//! rounds of node instances, the wire records, the event log). This store
//! owns the guarantees that must hold across every replica of an
//! active-active fleet, and that only the database can give
//! (`specs/State-Persistence.md`):
//!
//! - **One row per key.** [`WorkflowRunStore::insert`] is a uniqueness-enforced
//!   insert on (task, key); the primary key carries the server-derived run id
//!   of the same identity. Of two replicas starting one key exactly one
//!   inserts; the other reads the winner back.
//! - **A pinned definition.** The definition and asset bundle are columns the
//!   insert writes and nothing else ever does: a running execution keeps the
//!   revision it was admitted with.
//! - **One controller decision at a time.** [`WorkflowRunStore::commit_step`]
//!   writes the run by compare-and-swap on its revision and, in the SAME
//!   transaction, the node instances that step materialized or changed. A
//!   step that loses the swap writes nothing at all, so the instances of a
//!   run only ever reflect decisions made from the state they were written
//!   over — on whichever replica made them.
//! - **One instance per operation.** An instance's admitted operation is a
//!   column under a unique index.
//! - **A bounded task.** The per-task run limit is a predicate of the insert,
//!   and on PostgreSQL the inserts of one task serialize on a
//!   transaction-scoped advisory lock, so concurrent starts cannot overshoot
//!   it under READ COMMITTED.
//!
//! Every statement of [`WorkflowRunStore`] runs in a tenant transaction opened
//! by [`crate::Database::begin_tenant_tx`]: on hosted PostgreSQL it carries the
//! signed org context, so the forced `ah_tenant_isolation` policy binds each
//! statement to the organization in the database. The progress driver writes
//! through this same store, signed for each run's organization. The only read
//! outside it is the driver's scan ([`WorkflowRunSweepReader`]): on hosted it
//! runs as the product background login and sees only what its one named
//! SELECT policy admits ([`HOSTED_RUN_PROGRESS_POLICY`]: runs that are running
//! or blocked), and of those rows only [`HOSTED_BACKGROUND_RUN_COLUMNS`] —
//! never the definition, assets or document.

use sqlx::{Any, Row};

use crate::dialect::portable_conn;

/// The columns every run read selects, in the order [`WorkflowRunStore::map_run`]
/// reads them.
const RUN_COLUMNS: &str = "task_id, run_id, run_key, definition_digest, request_digest, status, \
     revision, depth, parent_run_id, definition, assets, document, created_at, updated_at";

/// The columns every instance read selects.
const INSTANCE_COLUMNS: &str = "task_id, run_id, instance_id, node_id, kind, parent_instance_id, \
     round, status, operation_id, revision, document, created_at, updated_at";

/// The advisory-lock namespace that serializes one task's run inserts on
/// PostgreSQL ([`WorkflowRunStore::insert`]).
const INSERT_LOCK_NAMESPACE: &str = "ah.workflow_runs.insert:";

/// One stored run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunRow {
    pub task_id: String,
    /// The server-derived run id (`run_…`).
    pub run_id: String,
    /// The caller-chosen stable key.
    pub key: String,
    /// The pinned definition's canonical digest.
    pub definition_digest: String,
    /// The digest of the start request; a replay under the same key must
    /// carry the same one.
    pub request_digest: String,
    /// The run status, duplicated out of the document for filtering.
    pub status: String,
    /// The compare-and-swap token; equal to the document's revision.
    pub revision: i64,
    /// The nested-workflow depth the run was admitted at (1 for a root run).
    pub depth: i64,
    /// The run this one is nested under, if any.
    pub parent_run_id: Option<String>,
    /// The pinned definition's canonical JSON. Written by the insert only.
    pub definition: String,
    /// The pinned asset bundle (`{path: content}` JSON). Written by the
    /// insert only.
    pub assets: String,
    /// The run record, as the server serializes it.
    pub document: String,
    pub created_at: String,
    pub updated_at: String,
}

/// One stored node instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInstanceRow {
    pub task_id: String,
    pub run_id: String,
    /// The server-derived instance id (`ni_…`).
    pub instance_id: String,
    /// The logical node id in the definition.
    pub node_id: String,
    pub kind: String,
    pub parent_instance_id: Option<String>,
    pub round: i64,
    pub status: String,
    /// The operation the instance admitted, if it has.
    pub operation_id: Option<String>,
    pub revision: i64,
    /// The instance record, as the server serializes it.
    pub document: String,
    pub created_at: String,
    pub updated_at: String,
}

/// What [`WorkflowRunStore::insert`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunInsertOutcome {
    /// The row was recorded; the caller owns the new run.
    Inserted,
    /// A run with the same identity already exists (another request, possibly
    /// on another replica, recorded it first). It is returned as stored.
    Exists(Box<WorkflowRunRow>),
    /// The task already holds `limit` runs; nothing was recorded.
    LimitReached,
}

/// One organization's view of the durable workflow runs.
pub struct WorkflowRunStore<'a> {
    database: &'a crate::Database,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> WorkflowRunStore<'a> {
    /// A store scoped to `tenant`'s organization: every statement runs in the
    /// organization's tenant transaction (signed on hosted PostgreSQL).
    pub fn new(database: &'a crate::Database, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { database, tenant }
    }

    fn org(&self) -> &str {
        self.tenant.org_id().as_str()
    }

    async fn begin(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        self.database.begin_tenant_tx(self.org()).await
    }

    /// The placeholder for the organization id: `org_id` has the type of
    /// `tasks.org_id` (the composite foreign key requires it), `uuid` on
    /// PostgreSQL and `TEXT` on SQLite.
    fn org_param(conn: &mut sqlx::AnyConnection) -> &'static str {
        if crate::db_time::conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        }
    }

    fn map_run(row: &sqlx::any::AnyRow) -> crate::Result<WorkflowRunRow> {
        Ok(WorkflowRunRow {
            task_id: row.try_get("task_id")?,
            run_id: row.try_get("run_id")?,
            key: row.try_get("run_key")?,
            definition_digest: row.try_get("definition_digest")?,
            request_digest: row.try_get("request_digest")?,
            status: row.try_get("status")?,
            revision: row.try_get("revision")?,
            depth: row.try_get("depth")?,
            parent_run_id: row.try_get("parent_run_id")?,
            definition: row.try_get("definition")?,
            assets: row.try_get("assets")?,
            document: row.try_get("document")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    fn map_instance(row: &sqlx::any::AnyRow) -> crate::Result<NodeInstanceRow> {
        Ok(NodeInstanceRow {
            task_id: row.try_get("task_id")?,
            run_id: row.try_get("run_id")?,
            instance_id: row.try_get("instance_id")?,
            node_id: row.try_get("node_id")?,
            kind: row.try_get("kind")?,
            parent_instance_id: row.try_get("parent_instance_id")?,
            round: row.try_get("round")?,
            status: row.try_get("status")?,
            operation_id: row.try_get("operation_id")?,
            revision: row.try_get("revision")?,
            document: row.try_get("document")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
        run_id: &str,
    ) -> crate::Result<Option<WorkflowRunRow>> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {RUN_COLUMNS} FROM workflow_runs \
                 WHERE org_id = {org} AND task_id = ? AND run_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(run_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_run).transpose()
    }

    async fn get_by_key_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
        key: &str,
    ) -> crate::Result<Option<WorkflowRunRow>> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {RUN_COLUMNS} FROM workflow_runs \
                 WHERE org_id = {org} AND task_id = ? AND run_key = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(key)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_run).transpose()
    }

    /// Serialize this transaction with every other run insert into `task_id`,
    /// until it commits or rolls back: a transaction-scoped advisory lock on
    /// PostgreSQL (under READ COMMITTED two inserts would otherwise each count
    /// the other out of the limit); nothing on SQLite, where the insert is the
    /// transaction's first statement and one writer runs at a time
    /// (`TaskOperationStore` makes the same choice, for the same reasons).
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

    /// Record a NEW run, unless one with the same identity exists or the task
    /// already holds `limit` runs.
    ///
    /// The insert is the statement that decides: `ON CONFLICT DO NOTHING`
    /// against both unique keys makes it exclusive across replicas, and the
    /// limit is a predicate of the same statement. A conflict is reported
    /// with the row that won, read in the same transaction.
    pub async fn insert(
        &self,
        row: &WorkflowRunRow,
        limit: usize,
    ) -> crate::Result<RunInsertOutcome> {
        let limit = i64::try_from(limit)
            .map_err(|_| crate::Error::generic("workflow run limit is out of range"))?;
        let mut tx = self.begin().await?;
        self.serialize_task_inserts(tx.as_mut(), &row.task_id).await?;
        let org = Self::org_param(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO workflow_runs (\
                     org_id, task_id, run_id, run_key, definition_digest, request_digest, \
                     status, revision, depth, parent_run_id, definition, assets, document, \
                     created_at, updated_at) \
                 SELECT {org}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ? \
                 WHERE (SELECT COUNT(*) FROM workflow_runs \
                        WHERE org_id = {org} AND task_id = ?) < ? \
                 ON CONFLICT DO NOTHING"
            ),
        );
        let inserted = sqlx::query(&sql)
            .bind(self.org())
            .bind(&row.task_id)
            .bind(&row.run_id)
            .bind(&row.key)
            .bind(&row.definition_digest)
            .bind(&row.request_digest)
            .bind(&row.status)
            .bind(row.revision)
            .bind(row.depth)
            .bind(row.parent_run_id.as_deref())
            .bind(&row.definition)
            .bind(&row.assets)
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
            RunInsertOutcome::Inserted
        } else if let Some(existing) =
            self.get_by_key_on(tx.as_mut(), &row.task_id, &row.key).await?
        {
            RunInsertOutcome::Exists(Box::new(existing))
        } else if let Some(existing) = self.get_on(tx.as_mut(), &row.task_id, &row.run_id).await? {
            RunInsertOutcome::Exists(Box::new(existing))
        } else {
            RunInsertOutcome::LimitReached
        };
        tx.commit().await?;
        Ok(outcome)
    }

    /// One run of a task.
    pub async fn get(&self, task_id: &str, run_id: &str) -> crate::Result<Option<WorkflowRunRow>> {
        let mut tx = self.begin().await?;
        let row = self.get_on(tx.as_mut(), task_id, run_id).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// A task's runs, in creation order (then id).
    pub async fn list(&self, task_id: &str) -> crate::Result<Vec<WorkflowRunRow>> {
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {RUN_COLUMNS} FROM workflow_runs WHERE org_id = {org} AND task_id = ? \
                 ORDER BY created_at, run_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(self.org()).bind(task_id).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        rows.iter().map(Self::map_run).collect()
    }

    /// Every node instance of a run, in materialization order.
    pub async fn instances(
        &self,
        task_id: &str,
        run_id: &str,
    ) -> crate::Result<Vec<NodeInstanceRow>> {
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {INSTANCE_COLUMNS} FROM workflow_node_instances \
                 WHERE org_id = {org} AND task_id = ? AND run_id = ? \
                 ORDER BY created_at, instance_id"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(self.org())
            .bind(task_id)
            .bind(run_id)
            .fetch_all(tx.as_mut())
            .await?;
        tx.commit().await?;
        rows.iter().map(Self::map_instance).collect()
    }

    /// Commit one controller step: replace the run if it still has
    /// `expected_revision`, and — in the same transaction — insert the
    /// instances the step materialized and replace the ones it changed.
    ///
    /// Returns `false`, writing NOTHING, when another writer advanced the run
    /// first; the caller re-reads the run and its instances and decides again.
    /// The run's swap is the transaction's first statement, so on SQLite the
    /// transaction is a writer from its start (see `TaskStore::update`), and
    /// on PostgreSQL the row lock it takes serializes concurrent steps of one
    /// run until commit. Because every instance write happens under a run
    /// swap, an instance insert that collides, or an update that matches no
    /// row, means an invariant broke rather than that a race was lost, and is
    /// an error that rolls the whole step back.
    pub async fn commit_step(
        &self,
        run: &WorkflowRunRow,
        expected_revision: i64,
        inserts: &[NodeInstanceRow],
        updates: &[NodeInstanceRow],
    ) -> crate::Result<bool> {
        if run.revision <= expected_revision {
            return Err(crate::Error::generic(format!(
                "workflow run {} must advance its revision past {expected_revision} (got {})",
                run.run_id, run.revision
            )));
        }
        let mut tx = self.begin().await?;
        let org = Self::org_param(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE workflow_runs SET status = ?, revision = ?, document = ?, updated_at = ? \
                 WHERE org_id = {org} AND task_id = ? AND run_id = ? AND revision = ?"
            ),
        );
        let swapped = sqlx::query(&sql)
            .bind(&run.status)
            .bind(run.revision)
            .bind(&run.document)
            .bind(&run.updated_at)
            .bind(self.org())
            .bind(&run.task_id)
            .bind(&run.run_id)
            .bind(expected_revision)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if swapped != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        let insert_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO workflow_node_instances (\
                     org_id, task_id, run_id, instance_id, node_id, kind, parent_instance_id, \
                     round, status, operation_id, revision, document, created_at, updated_at) \
                 VALUES ({org}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
            ),
        );
        for instance in inserts {
            Self::check_belongs(run, instance)?;
            sqlx::query(&insert_sql)
                .bind(self.org())
                .bind(&instance.task_id)
                .bind(&instance.run_id)
                .bind(&instance.instance_id)
                .bind(&instance.node_id)
                .bind(&instance.kind)
                .bind(instance.parent_instance_id.as_deref())
                .bind(instance.round)
                .bind(&instance.status)
                .bind(instance.operation_id.as_deref())
                .bind(instance.revision)
                .bind(&instance.document)
                .bind(&instance.created_at)
                .bind(&instance.updated_at)
                .execute(tx.as_mut())
                .await?;
        }
        let update_sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE workflow_node_instances \
                 SET status = ?, operation_id = ?, revision = ?, document = ?, updated_at = ? \
                 WHERE org_id = {org} AND task_id = ? AND run_id = ? AND instance_id = ?"
            ),
        );
        for instance in updates {
            Self::check_belongs(run, instance)?;
            let updated = sqlx::query(&update_sql)
                .bind(&instance.status)
                .bind(instance.operation_id.as_deref())
                .bind(instance.revision)
                .bind(&instance.document)
                .bind(&instance.updated_at)
                .bind(self.org())
                .bind(&instance.task_id)
                .bind(&instance.run_id)
                .bind(&instance.instance_id)
                .execute(tx.as_mut())
                .await?
                .rows_affected();
            if updated != 1 {
                tx.rollback().await?;
                return Err(crate::Error::generic(format!(
                    "workflow run {} changed instance {}, which it does not hold",
                    run.run_id, instance.instance_id
                )));
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    fn check_belongs(run: &WorkflowRunRow, instance: &NodeInstanceRow) -> crate::Result<()> {
        if instance.task_id != run.task_id || instance.run_id != run.run_id {
            return Err(crate::Error::generic(format!(
                "instance {} belongs to run {} of task {}, not to run {} of task {}",
                instance.instance_id, instance.run_id, instance.task_id, run.run_id, run.task_id
            )));
        }
        Ok(())
    }
}

/// The SELECT policy through which the hosted product background login
/// (`ah_session_delivery_worker`) lists the runs the progress driver brings
/// forward: those matching [`HOSTED_RUN_PROGRESS_POLICY_PREDICATE`]. It is the
/// login's only authority on `workflow_runs`: the scan is read-only, and every
/// write the driver then makes runs on the request login, signed for the
/// run's organization. `ah-migrate` creates it and the real-hosted boot
/// refuses to start unless it is exactly this.
pub const HOSTED_RUN_PROGRESS_POLICY: &str = "ah_workflow_run_progress_worker";

/// Runs with work left: the ones the progress driver has anything to do with.
/// A blocked run is included because what blocks it may change (an operation
/// it waits on resumed or reconciled).
pub const HOSTED_RUN_PROGRESS_POLICY_PREDICATE: &str = "status IN ('running', 'blocked')";

/// The only `workflow_runs` columns the hosted product background login may
/// read (a column-level SELECT `ah-migrate` converges and the real-hosted boot
/// checks): which run, of which task and organization, in which status,
/// created when. Never the definition, the asset bundle or the document.
pub const HOSTED_BACKGROUND_RUN_COLUMNS: [&str; 5] =
    ["org_id", "task_id", "run_id", "status", "created_at"];

/// A run the progress driver has to look at, as the background reader lists
/// it ([`WorkflowRunSweepReader::unsettled_after`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsettledRun {
    pub org_id: String,
    pub task_id: String,
    pub created_at: String,
    pub run_id: String,
}

/// The progress driver's scan of `workflow_runs` through the product
/// background login rather than a signed tenant transaction: the pass is
/// tenant-global background work and cannot sign as any one organization. On
/// local SQLite the background database is the server's own.
pub struct WorkflowRunSweepReader<'a> {
    database: &'a crate::Database,
}

impl<'a> WorkflowRunSweepReader<'a> {
    /// A reader over the background database.
    pub fn new(database: &'a crate::Database) -> Self {
        Self { database }
    }

    /// Up to `limit` runs that are running or blocked, of every organization,
    /// in (organization, task, creation, id) order, starting after `after` —
    /// one page of the progress driver's pass, keyset-paginated so runs that
    /// settle mid-pass shift nothing. Served by `idx_workflow_runs_unsettled`.
    pub async fn unsettled_after(
        &self,
        after: Option<&UnsettledRun>,
        limit: usize,
    ) -> crate::Result<Vec<UnsettledRun>> {
        let limit = i64::try_from(limit)
            .map_err(|_| crate::Error::generic("unsettled page size is out of range"))?;
        let mut conn = self.database.pool().acquire().await?;
        let sql = portable_conn(&mut conn, &unsettled_runs_sql(after.is_some()));
        let mut query = sqlx::query(&sql);
        if let Some(after) = after {
            query = query
                .bind(&after.org_id)
                .bind(&after.task_id)
                .bind(&after.created_at)
                .bind(&after.run_id);
        }
        let rows = query.bind(limit).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(UnsettledRun {
                    org_id: row.try_get("org_id")?,
                    task_id: row.try_get("task_id")?,
                    created_at: row.try_get("created_at")?,
                    run_id: row.try_get("run_id")?,
                })
            })
            .collect()
    }
}

/// One page of the driver's run scan; its filter, order and keyset are the
/// key of `idx_workflow_runs_unsettled`.
fn unsettled_runs_sql(keyset: bool) -> String {
    let keyset = if keyset {
        " AND (CAST(org_id AS TEXT), task_id, created_at, run_id) > (?, ?, ?, ?)"
    } else {
        ""
    };
    format!(
        "SELECT CAST(org_id AS TEXT) AS org_id, task_id, created_at, run_id \
         FROM workflow_runs \
         WHERE {HOSTED_RUN_PROGRESS_POLICY_PREDICATE}{keyset} \
         ORDER BY CAST(org_id AS TEXT), task_id, created_at, run_id \
         LIMIT ?"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tenant::TenantContext;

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

    fn run(task_id: &str, id: &str, key: &str) -> WorkflowRunRow {
        WorkflowRunRow {
            task_id: task_id.into(),
            run_id: id.into(),
            key: key.into(),
            definition_digest: "sha256:d".into(),
            request_digest: "sha256:r".into(),
            status: "running".into(),
            revision: 1,
            depth: 1,
            parent_run_id: None,
            definition: "{\"id\":\"w\"}".into(),
            assets: "{}".into(),
            document: "{}".into(),
            created_at: "2026-10-26T00:00:00Z".into(),
            updated_at: "2026-10-26T00:00:00Z".into(),
        }
    }

    fn instance(task_id: &str, run_id: &str, id: &str, operation: Option<&str>) -> NodeInstanceRow {
        NodeInstanceRow {
            task_id: task_id.into(),
            run_id: run_id.into(),
            instance_id: id.into(),
            node_id: "n".into(),
            kind: "script".into(),
            parent_instance_id: None,
            round: 0,
            status: "pending".into(),
            operation_id: operation.map(str::to_string),
            revision: 1,
            document: "{}".into(),
            created_at: "2026-10-26T00:00:00Z".into(),
            updated_at: "2026-10-26T00:00:00Z".into(),
        }
    }

    #[tokio::test]
    async fn insert_is_exclusive_per_key_and_bounded_per_task() {
        let db = seeded(&["t1", "t2"]).await;
        let tenant = TenantContext::default();
        let store = WorkflowRunStore::new(&db, &tenant);
        let first = run("t1", "run_a", "nightly");
        assert_eq!(
            store.insert(&first, 2).await.unwrap(),
            RunInsertOutcome::Inserted
        );
        // The same key under another id: the key decides, and the winner
        // comes back unchanged.
        let mut again = run("t1", "run_b", "nightly");
        again.request_digest = "sha256:other".into();
        assert_eq!(
            store.insert(&again, 2).await.unwrap(),
            RunInsertOutcome::Exists(Box::new(first.clone()))
        );
        store.insert(&run("t1", "run_c", "two"), 2).await.unwrap();
        assert_eq!(
            store.insert(&run("t1", "run_d", "three"), 2).await.unwrap(),
            RunInsertOutcome::LimitReached
        );
        // Another task's count is its own.
        assert_eq!(
            store.insert(&run("t2", "run_d", "three"), 2).await.unwrap(),
            RunInsertOutcome::Inserted
        );
        let listed: Vec<String> =
            store.list("t1").await.unwrap().into_iter().map(|row| row.run_id).collect();
        assert_eq!(listed, vec!["run_a".to_string(), "run_c".to_string()]);
    }

    #[tokio::test]
    async fn a_step_commits_its_instances_with_the_run_or_not_at_all() {
        let db = seeded(&["t1"]).await;
        let tenant = TenantContext::default();
        let store = WorkflowRunStore::new(&db, &tenant);
        let mut stored = run("t1", "run_a", "k");
        store.insert(&stored, 10).await.unwrap();

        stored.revision = 2;
        stored.document = "{\"step\":1}".into();
        let a = instance("t1", "run_a", "ni_a", None);
        assert!(store.commit_step(&stored, 1, std::slice::from_ref(&a), &[]).await.unwrap());

        // A stale step (it read revision 1) writes neither the run nor its
        // instances.
        let mut stale = stored.clone();
        stale.document = "{\"stale\":true}".into();
        let b = instance("t1", "run_a", "ni_b", None);
        assert!(!store.commit_step(&stale, 1, std::slice::from_ref(&b), &[]).await.unwrap());
        assert_eq!(
            store.get("t1", "run_a").await.unwrap(),
            Some(stored.clone())
        );
        let ids: Vec<String> = store
            .instances("t1", "run_a")
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.instance_id)
            .collect();
        assert_eq!(ids, vec!["ni_a".to_string()]);

        // An update binds the operation; a second instance cannot bind it too.
        stored.revision = 3;
        let mut admitted = a.clone();
        admitted.status = "running".into();
        admitted.operation_id = Some("op_1".into());
        admitted.revision = 2;
        assert!(
            store
                .commit_step(&stored, 2, &[], std::slice::from_ref(&admitted))
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .instances("t1", "run_a")
                .await
                .unwrap()
                .into_iter()
                .find(|row| row.operation_id.as_deref() == Some("op_1")),
            Some(admitted.clone())
        );
        stored.revision = 4;
        let twin = instance("t1", "run_a", "ni_c", Some("op_1"));
        assert!(store.commit_step(&stored, 3, &[twin], &[]).await.is_err());
        // The failed step rolled back the run's swap with it.
        assert_eq!(
            store.get("t1", "run_a").await.unwrap().map(|row| row.revision),
            Some(3)
        );
        // An update of an instance the run does not hold is an error too.
        let ghost = instance("t1", "run_a", "ni_ghost", None);
        assert!(store.commit_step(&stored, 3, &[], &[ghost]).await.is_err());
        // A step must advance the revision.
        assert!(store.commit_step(&stored, 4, &[], &[]).await.is_err());
    }

    #[tokio::test]
    async fn the_driver_scan_lists_only_runs_with_work_left_in_keyset_order() {
        let db = seeded(&["t1", "t2"]).await;
        let tenant = TenantContext::default();
        let store = WorkflowRunStore::new(&db, &tenant);
        let mut settled = run("t1", "run_s", "s");
        settled.status = "succeeded".into();
        store.insert(&settled, 10).await.unwrap();
        store.insert(&run("t1", "run_a", "a"), 10).await.unwrap();
        let mut blocked = run("t2", "run_b", "b");
        blocked.status = "blocked".into();
        store.insert(&blocked, 10).await.unwrap();
        let reader = WorkflowRunSweepReader::new(&db);
        let first = reader.unsettled_after(None, 1).await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].run_id, "run_a");
        let rest = reader.unsettled_after(first.last(), 10).await.unwrap();
        assert_eq!(
            rest.iter().map(|run| run.run_id.as_str()).collect::<Vec<_>>(),
            vec!["run_b"]
        );
    }

    /// The scan is a range read of its index in its own order (SQLite's
    /// plan; the PostgreSQL index has the same key).
    #[tokio::test]
    async fn the_unsettled_run_scan_is_a_range_read_of_its_index() {
        let db = seeded(&["t1"]).await;
        for keyset in [false, true] {
            let sql = format!("EXPLAIN QUERY PLAN {}", unsettled_runs_sql(keyset));
            let mut query = sqlx::query(&sql);
            if keyset {
                query = query.bind("o").bind("t").bind("c").bind("run");
            }
            let plan: Vec<String> = query
                .bind(10_i64)
                .fetch_all(db.pool())
                .await
                .unwrap()
                .iter()
                .map(|row| row.try_get::<String, _>("detail").unwrap())
                .collect();
            assert!(
                plan.iter().any(|step| step.contains("idx_workflow_runs_unsettled")),
                "keyset={keyset}: the scan does not use its index: {plan:?}"
            );
            assert!(
                !plan.iter().any(|step| step.contains("TEMP B-TREE")),
                "keyset={keyset}: the scan sorts instead of reading the index in order: {plan:?}"
            );
        }
    }
}
