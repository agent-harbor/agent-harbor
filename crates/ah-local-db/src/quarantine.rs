// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unknown-resource quarantine store — Durable-Execution-State-and-HA M3 §3.
//!
//! A tagged substrate resource that carries our `ah-owner=<deployment-id>`
//! tag but has **no matching `instance_leases` row** is NEVER deleted on
//! first sight. It can be the legitimate result of a DB restore to an
//! earlier point, an eventually-consistent provider `list`, a delayed/
//! partial tag write, an in-progress import/migration, a temporarily-
//! unreachable DB, or a deliberate recovery. The reconciler instead records
//! it durably here and only deletes after it:
//!
//! 1. is recorded durably + deployment ownership verified (this store);
//! 2. persists across **>= 2 successful inventory scans** AND meets a
//!    **minimum age**;
//! 3. has no restore/migration marker set (the reconciler skips while set);
//! 4. has had an operator **alert** emitted;
//! 5. only THEN is deleted.
//!
//! The durable row is retained after deletion so a late re-appearance of the
//! same resource is treated as a re-confirmation rather than restarting the
//! quarantine clock.

use sqlx::{AnyPool, Row};

use crate::dialect::portable;
use crate::instance_leases::{LeaseError, LeaseResult};

/// A durable quarantine record for one discovered-but-unleased resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineRecord {
    pub orchestrator: String,
    pub vm_id: String,
    pub owner: String,
    pub lease_id: Option<String>,
    pub cloud_resource_uri: Option<String>,
    pub session_group_id: Option<String>,
    /// Distinct successful inventory scans this resource was observed in.
    pub scan_count: i64,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub alerted_at: Option<String>,
    pub deleted_at: Option<String>,
}

/// What the reconciler observed about an unknown resource during one scan.
#[derive(Debug, Clone)]
pub struct ObservedUnknown {
    pub orchestrator: String,
    pub vm_id: String,
    pub owner: String,
    pub lease_id: Option<String>,
    pub cloud_resource_uri: Option<String>,
    pub session_group_id: Option<String>,
}

/// Store over the `unknown_resource_quarantine` table.
pub struct QuarantineStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> QuarantineStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record (or re-confirm) one unknown resource observed in the current
    /// inventory scan. On first sight it inserts a `scan_count = 1` row; on
    /// every subsequent DISTINCT scan it bumps `scan_count` and refreshes
    /// `last_seen_at`. Returns the resulting durable record so the caller
    /// can apply the quarantine threshold.
    ///
    /// `scan_id` is a monotonic per-pass token (e.g. the scan start
    /// timestamp): a `record_seen` repeated WITHIN the same scan does NOT
    /// double-count (the bump is gated on `last_seen_at <> scan_id`), so a
    /// resource that appears twice in one paginated `list` counts once.
    pub async fn record_seen(
        &self,
        obs: &ObservedUnknown,
        scan_id: &str,
    ) -> LeaseResult<QuarantineRecord> {
        // Insert-or-bump. The `ON CONFLICT` increments scan_count ONLY when
        // this is a new scan (last_seen_at differs from scan_id), so the
        // ">= 2 distinct scans" rule is enforced regardless of pagination /
        // repeated observation within one pass.
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO unknown_resource_quarantine
                (orchestrator, vm_id, owner, lease_id, cloud_resource_uri,
                 session_group_id, scan_count, first_seen_at, last_seen_at)
            VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?)
            ON CONFLICT(orchestrator, vm_id) DO UPDATE SET
                owner = excluded.owner,
                lease_id = excluded.lease_id,
                cloud_resource_uri = excluded.cloud_resource_uri,
                session_group_id = excluded.session_group_id,
                scan_count = unknown_resource_quarantine.scan_count
                    + CASE WHEN unknown_resource_quarantine.last_seen_at <> excluded.last_seen_at
                           THEN 1 ELSE 0 END,
                last_seen_at = excluded.last_seen_at,
                -- A re-appearance after a recorded delete is treated as a
                -- re-confirmation of the same resource, not a fresh clock.
                deleted_at = NULL
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(&obs.orchestrator)
            .bind(&obs.vm_id)
            .bind(&obs.owner)
            .bind(&obs.lease_id)
            .bind(&obs.cloud_resource_uri)
            .bind(&obs.session_group_id)
            .bind(scan_id)
            .bind(scan_id)
            .execute(self.pool)
            .await?;
        self.get(&obs.orchestrator, &obs.vm_id)
            .await?
            .ok_or_else(|| LeaseError::NotFound(format!("{}:{}", obs.orchestrator, obs.vm_id)))
    }

    /// Read one quarantine record.
    pub async fn get(
        &self,
        orchestrator: &str,
        vm_id: &str,
    ) -> LeaseResult<Option<QuarantineRecord>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT orchestrator, vm_id, owner, lease_id, cloud_resource_uri,
                   session_group_id, scan_count, first_seen_at, last_seen_at,
                   alerted_at, deleted_at
              FROM unknown_resource_quarantine
             WHERE orchestrator = ? AND vm_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(orchestrator)
            .bind(vm_id)
            .fetch_optional(self.pool)
            .await?;
        Ok(row.map(|r| row_to_record(&r)))
    }

    /// Mark that the operator alert has been emitted for this resource (so
    /// the reconciler does not re-alert on every scan). Idempotent.
    pub async fn mark_alerted(&self, orchestrator: &str, vm_id: &str) -> LeaseResult<()> {
        let now = crate::instance_leases::now_iso8601_pub();
        let sql = portable(
            self.pool,
            r#"
            UPDATE unknown_resource_quarantine
               SET alerted_at = COALESCE(alerted_at, ?)
             WHERE orchestrator = ? AND vm_id = ?
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(&now)
            .bind(orchestrator)
            .bind(vm_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Record that the resource has been deleted (after the quarantine
    /// threshold). Idempotent.
    pub async fn mark_deleted(&self, orchestrator: &str, vm_id: &str) -> LeaseResult<()> {
        let now = crate::instance_leases::now_iso8601_pub();
        let sql = portable(
            self.pool,
            r#"
            UPDATE unknown_resource_quarantine
               SET deleted_at = ?
             WHERE orchestrator = ? AND vm_id = ?
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(&now)
            .bind(orchestrator)
            .bind(vm_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }
}

fn row_to_record(row: &sqlx::any::AnyRow) -> QuarantineRecord {
    QuarantineRecord {
        orchestrator: row.get("orchestrator"),
        vm_id: row.get("vm_id"),
        owner: row.get("owner"),
        lease_id: row.get("lease_id"),
        cloud_resource_uri: row.get("cloud_resource_uri"),
        session_group_id: row.get("session_group_id"),
        scan_count: row.get("scan_count"),
        first_seen_at: row.get("first_seen_at"),
        last_seen_at: row.get("last_seen_at"),
        alerted_at: row.get("alerted_at"),
        deleted_at: row.get("deleted_at"),
    }
}
