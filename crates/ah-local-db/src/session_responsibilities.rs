// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Responsibility bindings (`specs/Session-Handles.md` SH-AREQ9, SH-AREQ10;
//! migration `20261129000100_session_responsibilities`).
//!
//! A **responsibility** is a label (`main-manager`) the operator binds to a
//! full handle (`m4:main-manager`) on the hub. The binding names the handle,
//! never a session id, so it follows the handle to every session that takes
//! it over with `--replace` (SH-AREQ5): `responsibility:<label>` names the
//! handle's live holder at the time it is read, and nobody rebinds anything
//! when the holder is relaunched.
//!
//! One handle per label in a tenant (the table's key is `(org_id, label)`),
//! so a label names at most one live session. The handle need not be held
//! when it is bound.
//!
//! In this version only SQLite stores serve bindings, as only they claim
//! handles (milestone M7 serves both on the hosted plane).

use ah_domain_types::session_handle::{
    ResponsibilityLabel, SessionName, qualifier_from_device_name,
};
use sqlx::Row;

use crate::dialect::portable_conn;
use crate::session_handles::{HandleBinding, SessionHandles};

/// One label bound to one handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsibilityBinding {
    /// The label.
    pub label: ResponsibilityLabel,
    /// The handle's qualifier, folded as [`qualifier_from_device_name`]
    /// folds a typed one.
    pub qualifier: String,
    /// The handle's name.
    pub name: SessionName,
    /// When the label was bound; `None` for a binding declared in the
    /// hub's configuration, which no write made.
    pub bound_at: Option<String>,
}

impl ResponsibilityBinding {
    /// A binding of `label` to `<qualifier>:<name>`, the qualifier folded.
    pub fn new(label: ResponsibilityLabel, qualifier: &str, name: SessionName) -> Self {
        Self {
            label,
            qualifier: qualifier_from_device_name(qualifier),
            name,
            bound_at: None,
        }
    }

    /// The bound handle in full, `<qualifier>:<name>`.
    pub fn handle_display(&self) -> String {
        format!("{}:{}", self.qualifier, self.name)
    }
}

/// Who holds a bound handle, as the hub knows it (SH-AREQ10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleHolder {
    /// A session that has not ended holds it now.
    Live(HandleBinding),
    /// No live session holds it. `last` is the session that held it last,
    /// with the time it ended when the hub recorded one; no newer session
    /// has registered with the handle since (it would be the last). `None`
    /// when no session ever held it.
    None {
        /// The last holder and when it ended.
        last: Option<(HandleBinding, Option<String>)>,
    },
}

/// The `session_responsibilities` table. Every function runs on a
/// caller-owned connection, normally the tenant's transaction.
pub struct SessionResponsibilities;

impl SessionResponsibilities {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<ResponsibilityBinding> {
        let label: String = row.try_get("label")?;
        let name: String = row.try_get("name")?;
        Ok(ResponsibilityBinding {
            label: ResponsibilityLabel::parse(&label)
                .map_err(|error| crate::Error::generic(format!("stored label: {error}")))?,
            qualifier: row.try_get("qualifier")?,
            name: SessionName::parse(&name)
                .map_err(|error| crate::Error::generic(format!("stored name: {error}")))?,
            bound_at: Some(row.try_get("bound_at")?),
        })
    }

    /// Bind `binding.label` to its handle in `org_id`, replacing the handle
    /// it was bound to before, which is returned. `bound_at` is the
    /// database's time.
    pub async fn bind_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding: &ResponsibilityBinding,
    ) -> crate::Result<Option<ResponsibilityBinding>> {
        take_write_lock(conn, org_id, &binding.label).await?;
        let previous = Self::get_on(conn, org_id, &binding.label).await?;
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO session_responsibilities (org_id, label, qualifier, name, bound_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, label) DO UPDATE SET \
                 qualifier = excluded.qualifier, name = excluded.name, \
                 bound_at = excluded.bound_at",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(binding.label.as_str())
            .bind(qualifier_from_device_name(&binding.qualifier))
            .bind(binding.name.as_str())
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(previous)
    }

    /// Remove the binding of `label` in `org_id`; the binding removed, or
    /// `None` when the label was not bound.
    pub async fn unbind_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        label: &ResponsibilityLabel,
    ) -> crate::Result<Option<ResponsibilityBinding>> {
        take_write_lock(conn, org_id, label).await?;
        let previous = Self::get_on(conn, org_id, label).await?;
        if previous.is_some() {
            let sql = portable_conn(
                conn,
                "DELETE FROM session_responsibilities WHERE org_id = ? AND label = ?",
            );
            sqlx::query(&sql).bind(org_id).bind(label.as_str()).execute(&mut *conn).await?;
        }
        Ok(previous)
    }

    /// The binding of `label` in `org_id`.
    pub async fn get_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        label: &ResponsibilityLabel,
    ) -> crate::Result<Option<ResponsibilityBinding>> {
        let sql = portable_conn(
            conn,
            "SELECT label, qualifier, name, bound_at FROM session_responsibilities \
              WHERE org_id = ? AND label = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(label.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Every binding of `org_id`, by label.
    pub async fn list_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
    ) -> crate::Result<Vec<ResponsibilityBinding>> {
        let sql = portable_conn(
            conn,
            "SELECT label, qualifier, name, bound_at FROM session_responsibilities \
              WHERE org_id = ? ORDER BY label",
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// Who holds `binding`'s handle now: its live holder, or what the hub
    /// knows of the last one (SH-AREQ10). Never an ended session as the
    /// holder.
    pub async fn holder_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        binding: &ResponsibilityBinding,
    ) -> crate::Result<HandleHolder> {
        let Some(found) =
            SessionHandles::resolve_full(conn, org_id, &binding.qualifier, &binding.name).await?
        else {
            return Ok(HandleHolder::None { last: None });
        };
        if !found.is_superseded() {
            return Ok(HandleHolder::Live(found));
        }
        let sql = portable_conn(
            conn,
            "SELECT ended_at FROM sessions WHERE CAST(org_id AS TEXT) = ? AND id = ?",
        );
        let ended_at: Option<String> = sqlx::query(&sql)
            .bind(org_id)
            .bind(&found.session_id)
            .fetch_optional(&mut *conn)
            .await?
            .map(|row| row.try_get::<Option<String>, _>("ended_at"))
            .transpose()?
            .flatten();
        Ok(HandleHolder::None {
            last: Some((found, ended_at)),
        })
    }
}

/// Take SQLite's write lock before the transaction's first read: in WAL mode
/// a transaction that reads first and then writes fails immediately with
/// SQLITE_BUSY_SNAPSHOT (extended code 517) when another connection
/// committed in between, whatever the busy timeout (see `models.rs`,
/// `update_task`). A write statement takes the lock even when it matches no
/// row; on PostgreSQL it is a no-op.
async fn take_write_lock(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    label: &ResponsibilityLabel,
) -> crate::Result<()> {
    let sql = portable_conn(
        conn,
        "UPDATE session_responsibilities SET qualifier = qualifier \
         WHERE org_id = ? AND label = ?",
    );
    sqlx::query(&sql).bind(org_id).bind(label.as_str()).execute(&mut *conn).await?;
    Ok(())
}
