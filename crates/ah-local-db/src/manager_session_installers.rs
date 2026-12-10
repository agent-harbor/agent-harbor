// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The installer of each Manager session (`manager_session_installers`,
//! migration `20261206001000_manager_session_installers`;
//! `specs/Manager-Agent.md` FM-AREQ52, FM23 step 5).
//!
//! A Manager session's credential is an owner JWT whose `sub` is the
//! Manager's installer, the first owner of the organization who talked to its
//! Manager. The server records it here when it launches the Manager session
//! and reads it back whenever it mints the session's credential (a launch, a
//! relaunch, a placement dispatch, one recovered after a restart, a resume),
//! so a restarted server still knows whom the Manager acts for. Only an owner
//! is ever recorded: the store takes what the caller resolved and does not
//! judge roles, so callers pass only an installer the server recorded as an
//! owner.
//!
//! On hosted PostgreSQL the table is under forced row-level security keyed by
//! `org_id` (a request-signed tenant relation: SELECT and INSERT for the
//! request login, nothing for any worker), so every statement runs in the
//! owning organization's signed tenant transaction
//! ([`crate::Database::begin_tenant_tx`]); on SQLite that is an ordinary
//! transaction.

use sqlx::Row;

use crate::Result;
use crate::dialect::portable_conn;

/// Access to `manager_session_installers`.
#[derive(Clone, Copy)]
pub struct ManagerSessionInstallers<'a> {
    database: &'a crate::Database,
}

impl std::fmt::Debug for ManagerSessionInstallers<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagerSessionInstallers").finish_non_exhaustive()
    }
}

impl<'a> ManagerSessionInstallers<'a> {
    /// The store over `database`, each statement in the owning organization's
    /// signed tenant transaction.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self { database }
    }

    /// Record `installer` as the installer of Manager session `session_id` of
    /// `org_id`, unless one is recorded: the first recorded installer stays.
    /// Answers whether this call wrote it. An empty installer is not one and
    /// writes nothing.
    pub async fn record(&self, org_id: &str, session_id: &str, installer: &str) -> Result<bool> {
        if installer.trim().is_empty() {
            return Ok(false);
        }
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "INSERT INTO manager_session_installers \
               (session_id, org_id, installer_user_id, recorded_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT (session_id) DO NOTHING",
        );
        let result = sqlx::query(&sql)
            .bind(session_id)
            .bind(org_id)
            .bind(installer)
            .bind(chrono::Utc::now().timestamp_millis())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// The installer recorded for Manager session `session_id` of `org_id`.
    pub async fn installer_of(&self, org_id: &str, session_id: &str) -> Result<Option<String>> {
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT installer_user_id FROM manager_session_installers \
             WHERE org_id = ? AND session_id = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
        row.map(|row| row.try_get::<String, _>("installer_user_id").map_err(Into::into))
            .transpose()
    }
}
