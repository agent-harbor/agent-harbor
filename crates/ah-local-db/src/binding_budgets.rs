// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Binding budgets (`specs/Execution-Profiles.md` § "Binding budgets";
//! campaign milestone WA5; migration
//! `20261017000100_conversation_dispatch_and_binding_budgets`).
//!
//! A binding — a schedule, a conversation channel — that starts launches on
//! its own may have a lifetime spend ceiling over every task it admitted,
//! child sessions included. Only the ceiling is stored: what was spent is
//! derived from the sessions of the binding's tasks on every read
//! (`ah_rest_server::binding_ledger`), so a reservation can never be leaked
//! by a missed decrement and the ledger survives a restart.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]): on hosted
//! PostgreSQL the table is under forced row-level security keyed by `org_id`.

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// The units a ceiling may count.
pub const BUDGET_UNITS: &[&str] = &["tokens", "usd"];

/// One stored ceiling.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredBindingBudget {
    /// The binding (`schedule:<id>`, `conversation:<channel-id>`).
    pub binding: String,
    /// One of [`BUDGET_UNITS`].
    pub unit: String,
    /// The ceiling (positive).
    pub total: f64,
    /// Who set it last.
    pub updated_by: Option<String>,
    /// When it was set last.
    pub updated_at: String,
}

/// The binding budgets of one organization.
pub struct BindingBudgets;

impl BindingBudgets {
    /// The ceiling of `binding`, if it has one.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding: &str,
    ) -> crate::Result<Option<StoredBindingBudget>> {
        let sql = portable_conn(
            conn,
            "SELECT binding, unit, total, updated_by, updated_at FROM binding_budgets \
             WHERE org_id = ? AND binding = ?",
        );
        let row = sqlx::query(&sql).bind(org_id).bind(binding).fetch_optional(&mut *conn).await?;
        row.map(|row| {
            Ok(StoredBindingBudget {
                binding: row.try_get("binding")?,
                unit: row.try_get("unit")?,
                total: row.try_get("total")?,
                updated_by: row.try_get("updated_by")?,
                updated_at: row.try_get("updated_at")?,
            })
        })
        .transpose()
    }

    /// Set `binding`'s ceiling (replacing the previous one: raising it is the
    /// top-up). `total` must be positive and finite and `unit` one of
    /// [`BUDGET_UNITS`].
    pub async fn put(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding: &str,
        unit: &str,
        total: f64,
        updated_by: Option<&str>,
    ) -> crate::Result<StoredBindingBudget> {
        if binding.is_empty() {
            return Err(crate::Error::generic("a binding budget needs a binding"));
        }
        if !BUDGET_UNITS.contains(&unit) {
            return Err(crate::Error::generic(format!(
                "{unit} is not a budget unit"
            )));
        }
        if !(total.is_finite() && total > 0.0) {
            return Err(crate::Error::generic(
                "a binding budget total must be positive",
            ));
        }
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO binding_budgets (org_id, binding, unit, total, updated_by, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, binding) DO UPDATE SET unit = excluded.unit, \
               total = excluded.total, updated_by = excluded.updated_by, \
               updated_at = excluded.updated_at",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(binding)
            .bind(unit)
            .bind(total)
            .bind(updated_by)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Self::get(conn, org_id, binding)
            .await?
            .ok_or_else(|| crate::Error::generic("a stored binding budget is not readable"))
    }

    /// Remove `binding`'s ceiling. Whether there was one.
    pub async fn delete(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding: &str,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "DELETE FROM binding_budgets WHERE org_id = ? AND binding = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(binding)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    const ORG: &str = "00000000-0000-0000-0000-000000000000";

    /// A ceiling is set, replaced (the top-up) and removed; invalid ceilings
    /// are refused.
    #[tokio::test]
    async fn a_ceiling_is_set_topped_up_and_removed() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
        let binding = "schedule:s1";
        assert!(BindingBudgets::get(tx.as_mut(), ORG, binding).await.unwrap().is_none());
        let set = BindingBudgets::put(tx.as_mut(), ORG, binding, "tokens", 100.0, Some("u1"))
            .await
            .expect("set");
        assert_eq!((set.unit.as_str(), set.total), ("tokens", 100.0));
        let topped = BindingBudgets::put(tx.as_mut(), ORG, binding, "tokens", 250.0, Some("u2"))
            .await
            .expect("top up");
        assert_eq!(topped.total, 250.0);
        assert_eq!(topped.updated_by.as_deref(), Some("u2"));
        for (unit, total) in [
            ("tokens", 0.0),
            ("tokens", -1.0),
            ("tokens", f64::NAN),
            ("eur", 5.0),
        ] {
            assert!(
                BindingBudgets::put(tx.as_mut(), ORG, binding, unit, total, None).await.is_err(),
                "{unit} {total} is refused"
            );
        }
        assert!(BindingBudgets::delete(tx.as_mut(), ORG, binding).await.unwrap());
        assert!(!BindingBudgets::delete(tx.as_mut(), ORG, binding).await.unwrap());
        tx.commit().await.expect("commit");
    }
}
