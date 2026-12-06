// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable database-restore barrier —
//! `specs/Durable-Execution-State-and-HA.md` § 3, "The barrier row and its
//! lifecycle", plan milestone M20 of
//! `milestones/Durable-Execution-State-and-HA.milestones.org`.
//!
//! Restoring the database to an earlier point while cloud resources keep
//! running leaves resources the restored database does not know, which a
//! reaper would delete. So destructive reconciliation stops cluster-wide until
//! the restore is reconciled and an operator approves:
//!
//! - **Raise** ([`RestoreBarrierStore::raise`]): the restore tooling writes a
//!   row, closed, before any replica serves.
//! - **Closed** while any row has no approval
//!   ([`RestoreBarrierStore::is_closed_on`]): every destructive worker reads
//!   it in the same transaction as its claim.
//! - **Progress** ([`RestoreBarrierStore::record_inventory`]): the
//!   reconciler's singleton holder records each account's inventory; when all
//!   are inventoried it marks the row reconciled
//!   ([`RestoreBarrierStore::mark_reconciled`]).
//! - **Approve** ([`RestoreBarrierStore::approve`]): refused until the row is
//!   reconciled; records the operator and advances `deletion_enabled`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::{portable, portable_conn};

/// One account/region's inventory under a restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryProgress {
    /// `true` when the account was inventoried; `false` when its inventory
    /// was deferred (the provider could not be listed).
    pub inventoried: bool,
    /// When this state was recorded (database time).
    pub at: String,
}

/// One restore's barrier row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreBarrier {
    pub restore_id: String,
    pub restored_horizon: String,
    pub raised_at: String,
    /// By account/region (the orchestrator id).
    pub inventory_progress: BTreeMap<String, InventoryProgress>,
    pub reconciled_at: Option<String>,
    pub approved_by: Option<String>,
    pub approval_note: Option<String>,
    pub approved_at: Option<String>,
    pub deletion_enabled: i64,
}

impl RestoreBarrier {
    /// Whether this row holds the barrier closed.
    pub fn is_open_row(&self) -> bool {
        self.approved_at.is_some()
    }
}

/// What [`RestoreBarrierStore::raise`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Raise {
    /// The row was written, closed.
    Raised,
    /// The same restore was already raised at the same horizon; nothing
    /// changed (the restore hook may run again after a failure).
    AlreadyRaised,
    /// The same restore was raised at another horizon; nothing changed.
    HorizonMismatch { recorded: String },
    /// Another restore is still closed; nothing changed.
    AnotherOpen { restore_id: String },
}

/// What [`RestoreBarrierStore::approve`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    /// Approved: `deletion_enabled` advanced to the carried generation.
    Approved { deletion_enabled: i64 },
    /// No such restore.
    Unknown,
    /// Already approved; nothing changed.
    AlreadyApproved,
    /// The restore is not reconciled yet; nothing changed.
    NotReconciled,
}

/// The `restore_barriers` table.
#[derive(Clone)]
pub struct RestoreBarrierStore {
    pool: AnyPool,
}

// Read-routing policy (§4): a barrier read off a lagging standby could let a
// worker delete while a restore is open. Strong reads only.
impl crate::connection::RoutedReads for RestoreBarrierStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

const COLUMNS: &str = "restore_id, restored_horizon, raised_at, inventory_progress, reconciled_at, \
                       approved_by, approval_note, approved_at, deletion_enabled";

fn row_to_barrier(row: &sqlx::any::AnyRow) -> crate::Result<RestoreBarrier> {
    let progress: String = row.try_get("inventory_progress")?;
    Ok(RestoreBarrier {
        restore_id: row.try_get("restore_id")?,
        restored_horizon: row.try_get("restored_horizon")?,
        raised_at: row.try_get("raised_at")?,
        inventory_progress: serde_json::from_str(&progress).unwrap_or_default(),
        reconciled_at: row.try_get("reconciled_at")?,
        approved_by: row.try_get("approved_by")?,
        approval_note: row.try_get("approval_note")?,
        approved_at: row.try_get("approved_at")?,
        deletion_enabled: row.try_get("deletion_enabled")?,
    })
}

impl RestoreBarrierStore {
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Whether the barrier is closed, read on the caller's transaction so a
    /// destructive worker sees it in the same transaction as its claim.
    pub async fn is_closed_on(conn: &mut sqlx::AnyConnection) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "SELECT 1 AS closed FROM restore_barriers WHERE approved_at IS NULL LIMIT 1",
        );
        Ok(sqlx::query(&sql).fetch_optional(&mut *conn).await?.is_some())
    }

    /// [`Self::is_closed_on`] on a connection of its own.
    pub async fn is_closed(&self) -> crate::Result<bool> {
        let mut conn = self.pool.acquire().await?;
        Self::is_closed_on(conn.as_mut()).await
    }

    /// Write `restore_id`'s row, closed, at `horizon`.
    pub async fn raise(&self, restore_id: &str, horizon: &str) -> crate::Result<Raise> {
        let mut tx = self.pool.begin().await?;
        // The same restore again (the hook rerun after a failure): a no-op at
        // the same horizon, refused at another.
        let same_sql = portable_conn(
            tx.as_mut(),
            "SELECT restored_horizon FROM restore_barriers WHERE restore_id = ?",
        );
        if let Some(row) =
            sqlx::query(&same_sql).bind(restore_id).fetch_optional(tx.as_mut()).await?
        {
            let recorded: String = row.try_get("restored_horizon")?;
            tx.rollback().await?;
            return Ok(if recorded == horizon {
                Raise::AlreadyRaised
            } else {
                Raise::HorizonMismatch { recorded }
            });
        }
        let open_sql = portable_conn(
            tx.as_mut(),
            "SELECT restore_id FROM restore_barriers WHERE approved_at IS NULL LIMIT 1",
        );
        if let Some(row) = sqlx::query(&open_sql).fetch_optional(tx.as_mut()).await? {
            let other: String = row.try_get("restore_id")?;
            tx.rollback().await?;
            return Ok(Raise::AnotherOpen { restore_id: other });
        }
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let insert = portable_conn(
            tx.as_mut(),
            "INSERT INTO restore_barriers (restore_id, restored_horizon, raised_at) \
             VALUES (?, ?, ?)",
        );
        sqlx::query(&insert)
            .bind(restore_id)
            .bind(horizon)
            .bind(&now)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(Raise::Raised)
    }

    /// Every barrier row, oldest first.
    pub async fn list(&self) -> crate::Result<Vec<RestoreBarrier>> {
        let sql = portable(
            &self.pool,
            &format!("SELECT {COLUMNS} FROM restore_barriers ORDER BY raised_at, restore_id"),
        )
        .await?;
        sqlx::query(&sql)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(row_to_barrier)
            .collect()
    }

    /// The closed rows, oldest first: the restores the reconciler is working
    /// through.
    pub async fn closed(&self) -> crate::Result<Vec<RestoreBarrier>> {
        Ok(self.list().await?.into_iter().filter(|row| !row.is_open_row()).collect())
    }

    /// Record `account`'s inventory under every closed restore.
    pub async fn record_inventory(&self, account: &str, inventoried: bool) -> crate::Result<()> {
        let now = db_now(&self.pool).await?;
        for barrier in self.closed().await? {
            let mut progress = barrier.inventory_progress;
            progress.insert(
                account.to_string(),
                InventoryProgress {
                    inventoried,
                    at: now.clone(),
                },
            );
            let json = serde_json::to_string(&progress)?;
            let sql = portable(
                &self.pool,
                "UPDATE restore_barriers SET inventory_progress = ? \
                  WHERE restore_id = ? AND approved_at IS NULL",
            )
            .await?;
            sqlx::query(&sql)
                .bind(&json)
                .bind(&barrier.restore_id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Mark every closed restore reconciled whose progress has every one of
    /// `accounts` inventoried; returns the restore ids it marked.
    pub async fn mark_reconciled(&self, accounts: &[String]) -> crate::Result<Vec<String>> {
        let now = db_now(&self.pool).await?;
        let mut marked = Vec::new();
        for barrier in self.closed().await? {
            if barrier.reconciled_at.is_some() {
                continue;
            }
            let complete = accounts.iter().all(|account| {
                barrier
                    .inventory_progress
                    .get(account)
                    .is_some_and(|progress| progress.inventoried)
            });
            if !complete {
                continue;
            }
            let sql = portable(
                &self.pool,
                "UPDATE restore_barriers SET reconciled_at = ? \
                  WHERE restore_id = ? AND approved_at IS NULL AND reconciled_at IS NULL",
            )
            .await?;
            sqlx::query(&sql)
                .bind(&now)
                .bind(&barrier.restore_id)
                .execute(&self.pool)
                .await?;
            marked.push(barrier.restore_id);
        }
        Ok(marked)
    }

    /// The operator's approval of `restore_id` (the runbook's step 5): only
    /// for a closed, reconciled row; sets the approval and advances
    /// `deletion_enabled` in one transaction.
    pub async fn approve(
        &self,
        restore_id: &str,
        operator: &str,
        note: Option<&str>,
    ) -> crate::Result<Approval> {
        let mut tx = self.pool.begin().await?;
        let select = portable_conn(
            tx.as_mut(),
            &format!("SELECT {COLUMNS} FROM restore_barriers WHERE restore_id = ?"),
        );
        let Some(row) = sqlx::query(&select).bind(restore_id).fetch_optional(tx.as_mut()).await?
        else {
            tx.rollback().await?;
            return Ok(Approval::Unknown);
        };
        let barrier = row_to_barrier(&row)?;
        if barrier.approved_at.is_some() {
            tx.rollback().await?;
            return Ok(Approval::AlreadyApproved);
        }
        if barrier.reconciled_at.is_none() {
            tx.rollback().await?;
            return Ok(Approval::NotReconciled);
        }
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let generation = barrier.deletion_enabled + 1;
        let update = portable_conn(
            tx.as_mut(),
            "UPDATE restore_barriers \
                SET approved_by = ?, approval_note = ?, approved_at = ?, deletion_enabled = ? \
              WHERE restore_id = ? AND approved_at IS NULL",
        );
        sqlx::query(&update)
            .bind(operator)
            .bind(note)
            .bind(&now)
            .bind(generation)
            .bind(restore_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(Approval::Approved {
            deletion_enabled: generation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    async fn store() -> (Database, RestoreBarrierStore) {
        let db = Database::open_in_memory().await.expect("open in-memory database");
        let store = RestoreBarrierStore::new(db.pool());
        (db, store)
    }

    /// Fails if the barrier is not closed from raise to approval, if a second
    /// restore can be raised over an open one, or if approval opens an
    /// unreconciled restore.
    #[tokio::test]
    async fn the_barrier_is_closed_from_raise_until_a_reconciled_restore_is_approved() {
        let (_db, store) = store().await;
        assert!(!store.is_closed().await.unwrap(), "no row: open");

        assert_eq!(
            store.raise("r1", "2026-12-01T00:00:00Z").await.unwrap(),
            Raise::Raised
        );
        assert_eq!(
            store.raise("r1", "2026-12-01T00:00:00Z").await.unwrap(),
            Raise::AlreadyRaised
        );
        assert_eq!(
            store.raise("r1", "latest").await.unwrap(),
            Raise::HorizonMismatch {
                recorded: "2026-12-01T00:00:00Z".to_string()
            }
        );
        assert_eq!(
            store.raise("r2", "2026-12-02T00:00:00Z").await.unwrap(),
            Raise::AnotherOpen {
                restore_id: "r1".to_string()
            }
        );
        assert!(store.is_closed().await.unwrap());

        assert_eq!(
            store.approve("r1", "ops", None).await.unwrap(),
            Approval::NotReconciled
        );
        assert!(
            store.is_closed().await.unwrap(),
            "a refused approval opens nothing"
        );

        let accounts = vec!["aws-ec2".to_string(), "gcp".to_string()];
        store.record_inventory("aws-ec2", true).await.unwrap();
        store.record_inventory("gcp", false).await.unwrap();
        assert!(
            store.mark_reconciled(&accounts).await.unwrap().is_empty(),
            "gcp deferred"
        );
        store.record_inventory("gcp", true).await.unwrap();
        assert_eq!(
            store.mark_reconciled(&accounts).await.unwrap(),
            vec!["r1".to_string()]
        );

        assert_eq!(
            store.approve("r1", "ops", Some("unknown set reviewed")).await.unwrap(),
            Approval::Approved {
                deletion_enabled: 1
            }
        );
        assert!(!store.is_closed().await.unwrap(), "approved: open");
        assert_eq!(
            store.approve("r1", "ops", None).await.unwrap(),
            Approval::AlreadyApproved
        );
        assert_eq!(
            store.approve("r9", "ops", None).await.unwrap(),
            Approval::Unknown
        );
        let rows = store.list().await.unwrap();
        assert_eq!(rows[0].approved_by.as_deref(), Some("ops"));
        assert_eq!(
            rows[0].approval_note.as_deref(),
            Some("unknown set reviewed")
        );
    }
}
