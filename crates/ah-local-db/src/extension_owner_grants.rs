// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Each organization's **owner grants record** (`specs/Extensions.md`
//! § "Capability-bearing parts and grants").
//!
//! A server organization has no configuration layer that may approve an
//! Extension's capabilities: every database configuration scope is an
//! administrator ceiling. Its approvals, and the install record of each
//! Extension it installed, are one `extensions`-rooted document per
//! organization, kept here and written only by the server's install, approve
//! and revoke routes. The org's `extensions` configuration fragment stays the
//! administrator ceiling over it.
//!
//! A write names the generation it read and is refused when the row moved
//! ([`ExtensionOwnerGrantsStore::commit`]), which is the compare-and-swap the
//! install transaction's `FragmentStore` contract requires.

use serde_json::Value as J;
use sqlx::{Any, AnyPool, Row};

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// One organization's owner grants record as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnerGrantsRecord {
    /// The `extensions`-rooted document.
    pub document: J,
    /// Its non-overridable pins (dotted key paths).
    pub enforced: Vec<String>,
    /// The generation the record was read at; `1` after the first write.
    pub generation: u64,
    /// The principal that last wrote it.
    pub updated_by: Option<String>,
}

/// Reads and writes [`OwnerGrantsRecord`]s.
///
/// Like the other tables no hosted path serves (`UNSERVED_TENANT_TABLES` in
/// `ah-migrate`), each operation runs in a plain transaction of the pool, not
/// a signed tenant transaction: installing an Extension on a multi-tenant
/// server is not offered, and every row is keyed by its organization.
#[derive(Clone)]
pub struct ExtensionOwnerGrantsStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExtensionOwnerGrantsStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// A store over `database`'s pool.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self::new(database.pool())
    }

    async fn begin_operation(&self, _org_id: &str) -> Result<sqlx::Transaction<'a, Any>> {
        Ok(self.pool.begin().await?)
    }

    /// The organization's record, or `None` when it has never been written.
    pub async fn load(&self, org_id: &str) -> Result<Option<OwnerGrantsRecord>> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT document, enforced, generation, updated_by \
             FROM extension_owner_grants WHERE org_id = ?",
        );
        let row = sqlx::query(&sql).bind(org_id).fetch_optional(tx.as_mut()).await?;
        let record = match row {
            None => None,
            Some(row) => {
                let document: String = row.try_get("document")?;
                let enforced: String = row.try_get("enforced")?;
                let generation: i64 = row.try_get("generation")?;
                Some(OwnerGrantsRecord {
                    document: serde_json::from_str(&document).map_err(|e| {
                        crate::Error::generic(format!("owner grants record of {org_id}: {e}"))
                    })?,
                    enforced: serde_json::from_str(&enforced).map_err(|e| {
                        crate::Error::generic(format!("owner grants pins of {org_id}: {e}"))
                    })?,
                    generation: u64::try_from(generation).map_err(|_| {
                        crate::Error::generic(format!(
                            "owner grants record of {org_id} has generation {generation}"
                        ))
                    })?,
                    updated_by: row.try_get("updated_by")?,
                })
            }
        };
        tx.commit().await?;
        Ok(record)
    }

    /// Replace the organization's record with `document` and `enforced`, but
    /// only if it is still at `expected` (`0` for a record never written).
    /// Returns whether the write happened; `false` means another write moved
    /// the record and nothing was changed.
    pub async fn commit(
        &self,
        org_id: &str,
        expected: u64,
        document: &J,
        enforced: &[String],
        updated_by: Option<&str>,
    ) -> Result<bool> {
        let next = i64::try_from(expected.saturating_add(1))
            .map_err(|_| crate::Error::generic("owner grants generation overflow"))?;
        let document = serde_json::to_string(document)
            .map_err(|e| crate::Error::generic(format!("serialize owner grants record: {e}")))?;
        let enforced = serde_json::to_string(enforced)
            .map_err(|e| crate::Error::generic(format!("serialize owner grants pins: {e}")))?;
        let mut tx = self.begin_operation(org_id).await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let affected = if expected == 0 {
            let sql = portable_conn(
                tx.as_mut(),
                "INSERT INTO extension_owner_grants \
                    (org_id, document, enforced, generation, updated_by, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (org_id) DO NOTHING",
            );
            sqlx::query(&sql)
                .bind(org_id)
                .bind(&document)
                .bind(&enforced)
                .bind(next)
                .bind(updated_by)
                .bind(&now)
                .execute(tx.as_mut())
                .await?
                .rows_affected()
        } else {
            let sql = portable_conn(
                tx.as_mut(),
                "UPDATE extension_owner_grants \
                 SET document = ?, enforced = ?, generation = ?, updated_by = ?, updated_at = ? \
                 WHERE org_id = ? AND generation = ?",
            );
            sqlx::query(&sql)
                .bind(&document)
                .bind(&enforced)
                .bind(next)
                .bind(updated_by)
                .bind(&now)
                .bind(org_id)
                .bind(next - 1)
                .execute(tx.as_mut())
                .await?
                .rows_affected()
        };
        tx.commit().await?;
        Ok(affected == 1)
    }

    /// Every organization that has a record, in order.
    pub async fn org_ids(&self) -> Result<Vec<String>> {
        let sql = crate::dialect::portable(
            self.pool,
            "SELECT org_id FROM extension_owner_grants ORDER BY org_id",
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("org_id").map_err(Into::into))
            .collect()
    }
}
