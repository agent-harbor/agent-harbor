// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Operations outbox store — Durable-Execution-State-and-HA M4 (§4/§5).
//!
//! The `operations` table is the durable outbox that makes every
//! state-changing substrate call **at-least-once delivered, effectively-once
//! at the provider**. The owning replica writes an `operations` row **in the
//! same transaction** as its lease/state change (see
//! [`OperationsStore::enqueue_in_tx`]), stamped with the canonical identity
//! tuple `{cell_id, shard_id, org_id, shard_epoch, operation_id}` and a
//! **provider-native idempotency token derived from `operation_id`**. An
//! operations worker then:
//!
//! 1. claims a queued row whose `next_attempt_at` is due — `FOR UPDATE SKIP
//!    LOCKED` on PostgreSQL, an atomic conditional `UPDATE` on SQLite (both
//!    give "exactly one worker claims each row");
//! 2. runs the substrate call **only while the shard epoch is still current**
//!    ([`OperationsStore::claim_next`] returns the carried `shard_epoch`; the
//!    worker compares it to the live `shards.epoch` for `(cell_id, shard_id)`
//!    and fences a stale-owner op);
//! 3. uses the **stable** `provider_idempotency_key` (never a freshly
//!    generated value) so a duplicate call from a stale owner is a provider
//!    no-op, not a second VM;
//! 4. on an ambiguous timeout marks the op [`OpState::Uncertain`], which the
//!    M3 reconciler resolves by adopting the existing resource by tag — never a
//!    blind re-create.

use sqlx::{AnyPool, Row, Transaction};

use crate::db_time::{backend_is_postgres, db_now, db_now_plus};
use crate::dialect::{portable, portable_conn};

/// The canonical identity tuple every lease/operation/command/executor-RPC/
/// dedupe/audit row carries (§4). `(cell_id, shard_id)` is the fencing key;
/// `shard_epoch` is compared ONLY within the same `(cell_id, shard_id)`;
/// `org_id` is scoping only, never fencing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityTuple {
    pub cell_id: String,
    pub org_id: String,
    pub shard_id: String,
    pub shard_epoch: i64,
    /// `operation_id` (outbox) or `command_id` (command queue).
    pub operation_id: String,
}

impl IdentityTuple {
    /// Build the canonical tuple.
    pub fn new(
        cell_id: impl Into<String>,
        org_id: impl Into<String>,
        shard_id: impl Into<String>,
        shard_epoch: i64,
        operation_id: impl Into<String>,
    ) -> Self {
        Self {
            cell_id: cell_id.into(),
            org_id: org_id.into(),
            shard_id: shard_id.into(),
            shard_epoch,
            operation_id: operation_id.into(),
        }
    }
}

/// The provider-native idempotency token a substrate create derives from an
/// `operation_id` (§4). It is **stable** for the lifetime of the op so a retry
/// — even from a stale owner — is a provider no-op rather than a second
/// resource. The exact provider field it maps to (AWS `ClientToken`, GCP
/// `requestId`, …) is the adapter's concern; this is just the seed value.
pub fn provider_idempotency_key(operation_id: &str) -> String {
    // The operation_id is already a unique, stable identifier; we use it
    // verbatim as the token seed so the mapping is deterministic and a retry
    // of the SAME operation always presents the SAME token.
    format!("ah-op-{operation_id}")
}

/// Age (seconds) past which a queued op is treated as **starving** and jumps
/// ahead of the weighted-fair org ordering (§4 "Age-based anti-starvation so an
/// old item is eventually served"). A row older than this in DB time is always
/// preferred over a younger row regardless of which org currently leads the
/// fair rotation, so no item is starved indefinitely. Configurable via
/// `AH_QUEUE_ANTISTARVE_SECS`.
pub fn antistarve_secs() -> i64 {
    std::env::var("AH_QUEUE_ANTISTARVE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_ANTISTARVE_SECS)
}

/// Default anti-starvation age: 5 minutes.
pub const DEFAULT_ANTISTARVE_SECS: i64 = 300;

/// Operation lifecycle state (`operations.state`, §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpState {
    Queued,
    Running,
    Succeeded,
    /// Ambiguous timeout: the provider call may or may not have taken effect.
    /// Resolved by the reconciler (adopt-by-tag), NEVER by a blind re-create.
    Uncertain,
    Failed,
}

impl OpState {
    pub fn as_str(&self) -> &'static str {
        match self {
            OpState::Queued => "queued",
            OpState::Running => "running",
            OpState::Succeeded => "succeeded",
            OpState::Uncertain => "uncertain",
            OpState::Failed => "failed",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => OpState::Queued,
            "running" => OpState::Running,
            "succeeded" => OpState::Succeeded,
            "uncertain" => OpState::Uncertain,
            "failed" => OpState::Failed,
            _ => return None,
        })
    }
}

/// Parameters for enqueueing an operation (§5 I1: written in the same txn as
/// the lease intent).
#[derive(Debug, Clone)]
pub struct EnqueueOp {
    pub identity: IdentityTuple,
    pub lease_id: Option<String>,
    /// create | delete | stop | start | snapshot | exec
    pub op_type: String,
    /// Free-form op input (JSON) — e.g. the create spec / tags reference.
    pub payload: Option<String>,
}

/// A claimed operation handed to a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedOp {
    pub operation_id: String,
    pub cell_id: String,
    pub shard_id: String,
    pub org_id: String,
    pub lease_id: Option<String>,
    pub shard_epoch: i64,
    pub op_type: String,
    pub provider_idempotency_key: String,
    pub attempt: i64,
    pub payload: Option<String>,
}

/// Errors specific to the operations store.
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("no operation with id {0:?}")]
    NotFound(String),
}

/// Result alias for operations-store calls.
pub type OpResult<T> = std::result::Result<T, OpError>;

/// Durable operations outbox store over the `operations` table.
pub struct OperationsStore<'a> {
    pool: &'a AnyPool,
}

// Read-routing policy (§4): operation state is in the strong-read set — a
// worker claims + resumes operations read-after-write, and resolving a
// `creating` lease against the ledger must see the latest committed op state.
impl crate::connection::RoutedReads for OperationsStore<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl<'a> OperationsStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// **§5 create path: lease intent + outbox op in ONE transaction.** Insert
    /// the `creating, desired=running` lease row (I1) AND the `operations`
    /// outbox row atomically, then commit — so a crash after this point always
    /// leaves both the durable lease trace and the fenced create intent. Both
    /// inserts are idempotent (`ON CONFLICT DO NOTHING`), so a retry of the same
    /// `(lease_id, operation_id)` is a no-op rather than a duplicate.
    pub async fn intend_lease_and_enqueue(
        &self,
        params: &crate::instance_leases::IntendParams,
        op: &EnqueueOp,
    ) -> OpResult<()> {
        let now = db_now(self.pool).await?;
        let lease_sql = portable(
            self.pool,
            r#"
            INSERT INTO instance_leases
                (lease_id, tenant_id, session_id, session_group_id,
                 orchestrator, lease_kind, state, desired,
                 region, team_id, shard_id, attributes,
                 created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, 'creating', 'running', ?, ?, ?, ?, ?, ?)
            ON CONFLICT(lease_id) DO NOTHING
            "#,
        )
        .await?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(&lease_sql)
            .bind(&params.lease_id)
            .bind(&params.tenant_id)
            .bind(&params.session_id)
            .bind(&params.session_group_id)
            .bind(&params.orchestrator)
            .bind(params.lease_kind.as_str())
            .bind(&params.region)
            .bind(&params.team_id)
            .bind(&params.shard_id)
            .bind(&params.attributes)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        Self::enqueue_in_tx(&mut tx, op, &now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Enqueue an op as a standalone committed write (idempotent on
    /// `operation_id`). For the §5 create path the launcher uses
    /// [`intend_lease_and_enqueue`](Self::intend_lease_and_enqueue) instead, so
    /// the op row and the `creating` lease land in ONE transaction.
    pub async fn enqueue(&self, op: &EnqueueOp) -> OpResult<()> {
        let now = db_now(self.pool).await?;
        let mut tx = self.pool.begin().await?;
        Self::enqueue_in_tx(&mut tx, op, &now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Enqueue an op **inside an open transaction** so it commits atomically
    /// with the caller's lease/state change (§5 I1). Idempotent on
    /// `operation_id` (a repeat is a no-op, never a duplicate row). The
    /// provider idempotency token is derived from `operation_id` here so it is
    /// stable for the op's whole life. `now` is the DB-time timestamp the
    /// caller computed via [`crate::db_time::db_now`] before opening the txn,
    /// so the op timestamps + initial `next_attempt_at` are host-clock
    /// independent.
    pub async fn enqueue_in_tx(
        tx: &mut Transaction<'_, sqlx::Any>,
        op: &EnqueueOp,
        now: &str,
    ) -> OpResult<()> {
        let token = provider_idempotency_key(&op.identity.operation_id);
        let sql = portable_conn(
            tx,
            r#"
            INSERT INTO operations
                (operation_id, cell_id, shard_id, org_id, lease_id, shard_epoch,
                 op_type, provider_idempotency_key, state, attempt, next_attempt_at,
                 payload, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'queued', 0, ?, ?, ?, ?)
            ON CONFLICT(operation_id) DO NOTHING
            "#,
        );
        sqlx::query(&sql)
            .bind(&op.identity.operation_id)
            .bind(&op.identity.cell_id)
            .bind(&op.identity.shard_id)
            .bind(&op.identity.org_id)
            .bind(&op.lease_id)
            .bind(op.identity.shard_epoch)
            .bind(&op.op_type)
            .bind(&token)
            .bind(now)
            .bind(&op.payload)
            .bind(now)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// **Claim the next due queued op for a worker — weighted-fair across orgs
    /// (§4).** Returns `None` when none are due. The claim is atomic —
    /// `FOR UPDATE SKIP LOCKED` on PostgreSQL, an atomic conditional `UPDATE` on
    /// SQLite — so exactly one worker takes each row. The claimed row moves to
    /// `running` with this worker's `claim_owner`/`claim_deadline` (DB time).
    /// The worker MUST then check the carried `shard_epoch` against the live
    /// shard epoch and fence a stale-owner op before touching the provider.
    ///
    /// **Selection is no longer bare FIFO** (§4 "Weighted fair dispatch across
    /// orgs, not bare FIFO"). Among due queued rows the candidate order is:
    ///
    /// 1. **Anti-starvation first** — any row older than [`antistarve_secs`] in
    ///    DB time is preferred regardless of org, so an old item is eventually
    ///    served and no org is starved indefinitely.
    /// 2. **Weighted-fair across orgs** — among non-starving rows, the org with
    ///    the FEWEST ops currently `running` (its in-flight deficit) leads, so a
    ///    single org flooding the queue cannot monopolize the workers while
    ///    other orgs wait.
    /// 3. **Oldest-first within the chosen org** (`created_at ASC`).
    pub async fn claim_next(
        &self,
        worker_node: &str,
        claim_ttl_secs: i64,
    ) -> OpResult<Option<ClaimedOp>> {
        let now = db_now(self.pool).await?;
        let claim_deadline = db_now_plus(self.pool, claim_ttl_secs).await?;
        // The DB-time cutoff before which a row counts as "starving" and jumps
        // the fair ordering. Computed in DB time so it is host-clock independent.
        let starve_cutoff = db_now_plus(self.pool, -antistarve_secs()).await?;

        if backend_is_postgres(self.pool).await? {
            {
                // Leaderless claim with weighted-fair + anti-starvation ordering.
                // $1 worker, $2 claim_deadline, $3 now, $4 starve_cutoff.
                let row = sqlx::query(
                    r#"
                    UPDATE operations SET
                        state = 'running',
                        claim_owner = $1,
                        claim_deadline = $2,
                        attempt = attempt + 1,
                        updated_at = $3
                    WHERE operation_id = (
                        SELECT q.operation_id FROM operations q
                         WHERE q.state = 'queued'
                           AND (q.next_attempt_at IS NULL OR q.next_attempt_at <= $3)
                         ORDER BY
                           CASE WHEN q.created_at <= $4 THEN 0 ELSE 1 END ASC,
                           (SELECT COUNT(*) FROM operations r
                              WHERE r.org_id = q.org_id AND r.state = 'running') ASC,
                           q.created_at ASC
                         FOR UPDATE SKIP LOCKED
                         LIMIT 1
                    )
                    RETURNING operation_id, cell_id, shard_id, org_id, lease_id,
                              shard_epoch, op_type, provider_idempotency_key,
                              attempt, payload
                    "#,
                )
                .bind(worker_node)
                .bind(&claim_deadline)
                .bind(&now)
                .bind(&starve_cutoff)
                .fetch_optional(self.pool)
                .await?;
                Ok(row.as_ref().map(row_to_claimed).transpose()?)
            }
        } else {
            {
                // SQLite: serialized writers. Pick one candidate id with the
                // SAME weighted-fair + anti-starvation ordering, then claim it
                // with a guarded UPDATE; if a sibling grabbed it first the
                // UPDATE affects 0 rows and we retry the loop a bounded number
                // of times.
                for _ in 0..32 {
                    let candidate: Option<String> = sqlx::query(
                        r#"
                        SELECT q.operation_id FROM operations q
                         WHERE q.state = 'queued'
                           AND (q.next_attempt_at IS NULL OR q.next_attempt_at <= ?)
                         ORDER BY
                           CASE WHEN q.created_at <= ? THEN 0 ELSE 1 END ASC,
                           (SELECT COUNT(*) FROM operations r
                              WHERE r.org_id = q.org_id AND r.state = 'running') ASC,
                           q.created_at ASC
                         LIMIT 1
                        "#,
                    )
                    .bind(&now)
                    .bind(&starve_cutoff)
                    .fetch_optional(self.pool)
                    .await?
                    .map(|r| r.try_get::<String, _>("operation_id"))
                    .transpose()?;

                    let Some(op_id) = candidate else {
                        return Ok(None);
                    };

                    let affected = sqlx::query(
                        r#"
                        UPDATE operations SET
                            state = 'running',
                            claim_owner = ?,
                            claim_deadline = ?,
                            attempt = attempt + 1,
                            updated_at = ?
                         WHERE operation_id = ? AND state = 'queued'
                        "#,
                    )
                    .bind(worker_node)
                    .bind(&claim_deadline)
                    .bind(&now)
                    .bind(&op_id)
                    .execute(self.pool)
                    .await?
                    .rows_affected();

                    if affected > 0 {
                        let row = sqlx::query(
                            r#"
                            SELECT operation_id, cell_id, shard_id, org_id, lease_id,
                                   shard_epoch, op_type, provider_idempotency_key,
                                   attempt, payload
                              FROM operations WHERE operation_id = ?
                            "#,
                        )
                        .bind(&op_id)
                        .fetch_one(self.pool)
                        .await?;
                        return Ok(Some(row_to_claimed(&row)?));
                    }
                    // Lost the race; try the next candidate.
                }
                Ok(None)
            }
        }
    }

    /// Mark a claimed op `succeeded`, recording the provider handle (vm id /
    /// resource uri) and an optional JSON result.
    pub async fn mark_succeeded(
        &self,
        operation_id: &str,
        provider_handle: Option<&str>,
        result: Option<&str>,
    ) -> OpResult<()> {
        let now = db_now(self.pool).await?;
        self.set_terminal(
            operation_id,
            OpState::Succeeded,
            provider_handle,
            result,
            &now,
        )
        .await
    }

    /// Mark a claimed op [`OpState::Uncertain`] — an ambiguous timeout where
    /// the provider call may or may not have taken effect. The reconciler
    /// resolves it (adopt-by-tag), NEVER a blind re-create.
    pub async fn mark_uncertain(&self, operation_id: &str, result: Option<&str>) -> OpResult<()> {
        let now = db_now(self.pool).await?;
        self.set_terminal(operation_id, OpState::Uncertain, None, result, &now).await
    }

    /// Mark a claimed op `failed` (a terminal provider rejection / fence).
    pub async fn mark_failed(&self, operation_id: &str, result: Option<&str>) -> OpResult<()> {
        let now = db_now(self.pool).await?;
        self.set_terminal(operation_id, OpState::Failed, None, result, &now).await
    }

    /// Requeue a `running` op for a later retry (transient failure), gating it
    /// behind `next_attempt_at = db_now + backoff_secs`.
    pub async fn requeue(&self, operation_id: &str, backoff_secs: i64) -> OpResult<()> {
        let now = db_now(self.pool).await?;
        let next = db_now_plus(self.pool, backoff_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE operations
               SET state = 'queued', next_attempt_at = ?, claim_owner = NULL,
                   claim_deadline = NULL, updated_at = ?
             WHERE operation_id = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&next)
            .bind(&now)
            .bind(operation_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(OpError::NotFound(operation_id.to_string()));
        }
        Ok(())
    }

    async fn set_terminal(
        &self,
        operation_id: &str,
        state: OpState,
        provider_handle: Option<&str>,
        result: Option<&str>,
        now: &str,
    ) -> OpResult<()> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE operations
               SET state = ?,
                   provider_handle = COALESCE(?, provider_handle),
                   result = COALESCE(?, result),
                   claim_owner = NULL, claim_deadline = NULL,
                   updated_at = ?
             WHERE operation_id = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(state.as_str())
            .bind(provider_handle)
            .bind(result)
            .bind(now)
            .bind(operation_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(OpError::NotFound(operation_id.to_string()));
        }
        Ok(())
    }

    /// Read an op's state.
    pub async fn state_of(&self, operation_id: &str) -> OpResult<Option<OpState>> {
        let sql = portable(
            self.pool,
            "SELECT state FROM operations WHERE operation_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(operation_id).fetch_optional(self.pool).await?;
        match row {
            None => Ok(None),
            Some(row) => {
                let s: String = row.try_get("state")?;
                Ok(OpState::from_str(&s))
            }
        }
    }

    /// Read an op's provider handle (the recorded resource id).
    pub async fn provider_handle_of(&self, operation_id: &str) -> OpResult<Option<String>> {
        let sql = portable(
            self.pool,
            "SELECT provider_handle FROM operations WHERE operation_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(operation_id).fetch_optional(self.pool).await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(row.try_get::<Option<String>, _>("provider_handle")?),
        }
    }

    /// Read the stable `provider_idempotency_key` of the `create` operation
    /// that provisioned a given lease (Durable-Execution-State-and-HA §4/§5).
    ///
    /// The reconciler uses this to recompute the deterministic resource name
    /// ([`ah_cloud_vm::deterministic_vm_name`]) for a tagless,
    /// deterministic-naming provider (OVH): on a lost-response create the worker
    /// marks the op `uncertain` without ever recording a `vm_id`, so the live
    /// instance can be matched back to its lease by NAME — recomputed from this
    /// stable token — when neither a tag nor a recorded `vm_id` matches.
    ///
    /// Returns the most recently created `create` op's key for the lease, or
    /// `None` when no create op exists for it.
    pub async fn create_idempotency_key_for_lease(
        &self,
        lease_id: &str,
    ) -> OpResult<Option<String>> {
        let sql = portable(
            self.pool,
            "SELECT provider_idempotency_key FROM operations \
             WHERE lease_id = ? AND op_type = 'create' \
             ORDER BY created_at DESC LIMIT 1",
        )
        .await?;
        let row = sqlx::query(&sql).bind(lease_id).fetch_optional(self.pool).await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row.try_get::<String, _>("provider_idempotency_key")?)),
        }
    }

    /// Test/harness support: force an op's `created_at` to a DB-time value
    /// `offset_secs` from `db_now` (negative = into the past), so a test can
    /// model an aged/starving queue item for the weighted-fair anti-starvation
    /// path without sleeping. Production never needs this. Returns an error if
    /// the op does not exist.
    pub async fn set_created_at_for_test(
        &self,
        operation_id: &str,
        offset_secs: i64,
    ) -> OpResult<()> {
        let ts = db_now_plus(self.pool, offset_secs).await?;
        let sql = portable(
            self.pool,
            "UPDATE operations SET created_at = ? WHERE operation_id = ?",
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&ts)
            .bind(operation_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(OpError::NotFound(operation_id.to_string()));
        }
        Ok(())
    }

    /// List ops in the [`OpState::Uncertain`] state — the reconciler's working
    /// set for ambiguous-timeout resolution.
    pub async fn list_uncertain(&self) -> OpResult<Vec<ClaimedOp>> {
        let rows = sqlx::query(
            r#"
            SELECT operation_id, cell_id, shard_id, org_id, lease_id, shard_epoch,
                   op_type, provider_idempotency_key, attempt, payload
              FROM operations WHERE state = 'uncertain' ORDER BY created_at
            "#,
        )
        .fetch_all(self.pool)
        .await?;
        rows.iter().map(row_to_claimed).collect()
    }
}

fn row_to_claimed(row: &sqlx::any::AnyRow) -> OpResult<ClaimedOp> {
    Ok(ClaimedOp {
        operation_id: row.try_get("operation_id")?,
        cell_id: row.try_get("cell_id")?,
        shard_id: row.try_get("shard_id")?,
        org_id: row.try_get("org_id")?,
        lease_id: row.try_get("lease_id")?,
        shard_epoch: row.try_get("shard_epoch")?,
        op_type: row.try_get("op_type")?,
        provider_idempotency_key: row.try_get("provider_idempotency_key")?,
        attempt: row.try_get("attempt")?,
        payload: row.try_get("payload")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    fn ident(op_id: &str) -> IdentityTuple {
        IdentityTuple::new("c", "org-1", "org-1:session:0", 1, op_id)
    }

    #[tokio::test]
    async fn enqueue_claim_succeed_roundtrip_and_idempotent() {
        let db = Database::open_in_memory().await.unwrap();
        let store = OperationsStore::new(db.pool());
        let op = EnqueueOp {
            identity: ident("op-1"),
            lease_id: Some("lease-1".to_string()),
            op_type: "create".to_string(),
            payload: None,
        };
        store.enqueue(&op).await.unwrap();
        // Idempotent on operation_id: a repeat is a no-op.
        store.enqueue(&op).await.unwrap();
        assert_eq!(store.state_of("op-1").await.unwrap(), Some(OpState::Queued));

        // Claim moves it to running; the token is the stable derived value.
        let claimed = store.claim_next("worker", 60).await.unwrap().expect("claim");
        assert_eq!(claimed.operation_id, "op-1");
        assert_eq!(
            claimed.provider_idempotency_key,
            provider_idempotency_key("op-1")
        );
        assert_eq!(
            store.state_of("op-1").await.unwrap(),
            Some(OpState::Running)
        );
        // No second claim while running.
        assert!(store.claim_next("worker", 60).await.unwrap().is_none());

        store.mark_succeeded("op-1", Some("vm-1"), None).await.unwrap();
        assert_eq!(
            store.state_of("op-1").await.unwrap(),
            Some(OpState::Succeeded)
        );
        assert_eq!(
            store.provider_handle_of("op-1").await.unwrap().as_deref(),
            Some("vm-1")
        );
    }

    #[tokio::test]
    async fn uncertain_is_listed_for_reconcile() {
        let db = Database::open_in_memory().await.unwrap();
        let store = OperationsStore::new(db.pool());
        store
            .enqueue(&EnqueueOp {
                identity: ident("op-u"),
                lease_id: Some("lease-u".to_string()),
                op_type: "create".to_string(),
                payload: None,
            })
            .await
            .unwrap();
        store.claim_next("w", 60).await.unwrap().unwrap();
        store.mark_uncertain("op-u", None).await.unwrap();
        let uncertain = store.list_uncertain().await.unwrap();
        assert_eq!(uncertain.len(), 1);
        assert_eq!(uncertain[0].operation_id, "op-u");
    }
}
