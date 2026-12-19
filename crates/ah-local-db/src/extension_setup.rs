// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extension setup plans and their operation records (`specs/Extensions.md`
//! § "The setup plan and its operations"; milestone VA-I4; migration
//! `20261216130000_extension_setup`).
//!
//! The store keeps what the hub decided and did, not how: a plan's operations
//! are the JSON the hub validated (`ah_extensions::setup`), and a record's
//! before- and after-values are the JSON the hub read and wrote. Reads and
//! writes are scoped to one organization. A single-operator hub's feature
//! (Hosted-Tenant-Isolation.md, class U): the store runs on the pool, outside
//! any tenant transaction.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// A plan's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupPlanState {
    /// Waiting for a person's decision.
    Pending,
    /// Approved; operations may be applied in order.
    Approved,
    /// The person rejected it.
    Rejected,
    /// Every operation was applied.
    Applied,
    /// An operation failed; the applied ones were reverted.
    Failed,
    /// Reverted on removal, disable or an update that dropped `[setup]`.
    Reverted,
    /// A re-run's newer plan replaced it (its operations reverted first).
    Replaced,
}

impl SetupPlanState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Applied => "applied",
            Self::Failed => "failed",
            Self::Reverted => "reverted",
            Self::Replaced => "replaced",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "approved" => Self::Approved,
            "rejected" => Self::Rejected,
            "applied" => Self::Applied,
            "failed" => Self::Failed,
            "reverted" => Self::Reverted,
            "replaced" => Self::Replaced,
            _ => return None,
        })
    }
}

/// A plan as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupPlanRow {
    pub plan_id: String,
    pub org_id: String,
    pub extension: String,
    /// The typed operations, as JSON.
    pub operations: String,
    pub plan_hash: String,
    pub approval_request_id: Option<String>,
    pub state: SetupPlanState,
    pub requested_by: String,
    pub created_at: String,
    pub updated_at: String,
}

/// One applied operation's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupRecordRow {
    pub plan_id: String,
    pub op_index: i64,
    /// The operation, as JSON.
    pub operation: String,
    pub target: String,
    /// The target's value before the operation, as JSON; `None` when it was
    /// absent.
    pub before_value: Option<String>,
    /// The value the operation wrote, as JSON.
    pub after_value: String,
    pub applied_at: String,
    pub reverted_at: Option<String>,
    /// Why the revert left it (its target changed since).
    pub left_reason: Option<String>,
}

const PLAN_COLUMNS: &str = "plan_id, org_id, extension, operations, plan_hash, approval_request_id, state, \
     requested_by, created_at, updated_at";
const RECORD_COLUMNS: &str = "plan_id, op_index, operation, target, before_present, before_value, after_value, \
     applied_at, reverted_at, left_reason";

fn plan_from(row: &sqlx::any::AnyRow) -> Result<SetupPlanRow> {
    let state: String = row.try_get("state")?;
    Ok(SetupPlanRow {
        plan_id: row.try_get("plan_id")?,
        org_id: row.try_get("org_id")?,
        extension: row.try_get("extension")?,
        operations: row.try_get("operations")?,
        plan_hash: row.try_get("plan_hash")?,
        approval_request_id: row.try_get("approval_request_id")?,
        state: SetupPlanState::parse(&state).ok_or_else(|| {
            sqlx::Error::Decode(format!("unknown setup plan state {state:?}").into())
        })?,
        requested_by: row.try_get("requested_by")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn record_from(row: &sqlx::any::AnyRow) -> Result<SetupRecordRow> {
    let present: i64 = row.try_get("before_present")?;
    let before: Option<String> = row.try_get("before_value")?;
    Ok(SetupRecordRow {
        plan_id: row.try_get("plan_id")?,
        op_index: row.try_get("op_index")?,
        operation: row.try_get("operation")?,
        target: row.try_get("target")?,
        before_value: if present != 0 { before } else { None },
        after_value: row.try_get("after_value")?,
        applied_at: row.try_get("applied_at")?,
        reverted_at: row.try_get("reverted_at")?,
        left_reason: row.try_get("left_reason")?,
    })
}

/// The setup plans and records of one database.
#[derive(Clone)]
pub struct ExtensionSetupStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExtensionSetupStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    pub fn for_database(database: &'a crate::Database) -> Self {
        Self::new(database.pool())
    }

    /// Store a submitted plan, pending. Its times are the database's.
    pub async fn create_plan(&self, plan: &SetupPlanRow) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO extension_setup_plans ({PLAN_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
            ),
        );
        sqlx::query(&sql)
            .bind(&plan.plan_id)
            .bind(&plan.org_id)
            .bind(&plan.extension)
            .bind(&plan.operations)
            .bind(&plan.plan_hash)
            .bind(&plan.approval_request_id)
            .bind(SetupPlanState::Pending.as_str())
            .bind(&plan.requested_by)
            .bind(&now)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A plan of the organization.
    pub async fn plan(&self, org_id: &str, plan_id: &str) -> Result<Option<SetupPlanRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!(
                "SELECT {PLAN_COLUMNS} FROM extension_setup_plans WHERE org_id = ? AND plan_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(plan_id)
            .fetch_optional(conn.as_mut())
            .await?;
        row.as_ref().map(plan_from).transpose()
    }

    /// The organization's plans for an Extension, newest first.
    pub async fn plans(&self, org_id: &str, extension: &str) -> Result<Vec<SetupPlanRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!(
                "SELECT {PLAN_COLUMNS} FROM extension_setup_plans WHERE org_id = ? AND extension = ? \
                 ORDER BY created_at DESC, plan_id DESC"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(extension).fetch_all(conn.as_mut()).await?;
        rows.iter().map(plan_from).collect()
    }

    /// Set a plan's approval request id.
    pub async fn set_approval_request(
        &self,
        org_id: &str,
        plan_id: &str,
        request_id: &str,
    ) -> Result<()> {
        self.update(org_id, plan_id, "approval_request_id = ?", request_id).await
    }

    /// Move a plan to `state`. Returns whether it was in `from`: the move is
    /// a compare-and-swap, so two concurrent moves cannot both happen.
    pub async fn transition(
        &self,
        org_id: &str,
        plan_id: &str,
        from: SetupPlanState,
        to: SetupPlanState,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE extension_setup_plans SET state = ?, updated_at = ? WHERE org_id = ? AND plan_id = ? AND state = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(to.as_str())
            .bind(&now)
            .bind(org_id)
            .bind(plan_id)
            .bind(from.as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(affected == 1)
    }

    async fn update(&self, org_id: &str, plan_id: &str, set: &str, value: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE extension_setup_plans SET {set}, updated_at = ? WHERE org_id = ? AND plan_id = ?"
            ),
        );
        sqlx::query(&sql)
            .bind(value)
            .bind(&now)
            .bind(org_id)
            .bind(plan_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Record an applied operation. Its `applied_at` is the database's time.
    /// A second record for the same index is refused by the primary key.
    pub async fn record_applied(&self, org_id: &str, record: &SetupRecordRow) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "INSERT INTO extension_setup_records \
                (plan_id, org_id, op_index, operation, target, before_present, before_value, after_value, applied_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        );
        sqlx::query(&sql)
            .bind(&record.plan_id)
            .bind(org_id)
            .bind(record.op_index)
            .bind(&record.operation)
            .bind(&record.target)
            .bind(i64::from(record.before_value.is_some()))
            .bind(&record.before_value)
            .bind(&record.after_value)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A plan's records, in plan order.
    pub async fn records(&self, org_id: &str, plan_id: &str) -> Result<Vec<SetupRecordRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!(
                "SELECT {RECORD_COLUMNS} FROM extension_setup_records WHERE org_id = ? AND plan_id = ? ORDER BY op_index"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(plan_id).fetch_all(conn.as_mut()).await?;
        rows.iter().map(record_from).collect()
    }

    /// Mark a record reverted (`left_reason` `None`) or left (`Some(why)`).
    pub async fn mark_reverted(
        &self,
        org_id: &str,
        plan_id: &str,
        op_index: i64,
        left_reason: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE extension_setup_records SET reverted_at = ?, left_reason = ? \
             WHERE org_id = ? AND plan_id = ? AND op_index = ? AND reverted_at IS NULL",
        );
        sqlx::query(&sql)
            .bind(&now)
            .bind(left_reason)
            .bind(org_id)
            .bind(plan_id)
            .bind(op_index)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
