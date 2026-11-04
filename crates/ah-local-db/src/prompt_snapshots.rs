// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-session prompt snapshots (`session_prompt_snapshots`, migration
//! `20261027000100_session_prompt_snapshots`; `specs/Enabled-Practices.md`
//! § "Prompt assembly").
//!
//! The store holds the JSON document the prompt assembly produced for a
//! session, opaque to it: `ah_prompt_assembly::PromptSnapshot` owns the format.
//! A snapshot is written once per session — assembly happens at creation — and
//! read back when the session is resumed or forked, or when a sub-session
//! inherits its parent's configuration and Extension versions.
//!
//! On hosted PostgreSQL the table is under forced row-level security keyed by
//! `org_id` (a request-signed tenant relation: SELECT and INSERT for the
//! request login, nothing for any worker), so a store built with
//! [`PromptSnapshotStore::for_database`] runs every statement in the owning
//! organization's signed tenant transaction
//! ([`crate::Database::begin_tenant_tx`]); on SQLite that is an ordinary
//! transaction.

use sqlx::{Any, AnyPool, Row};

use crate::Result;
use crate::dialect::portable_conn;

/// One recorded snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPromptSnapshot {
    /// The session it belongs to.
    pub session_id: String,
    /// The owning organization.
    pub org_id: String,
    /// The session's role.
    pub role: String,
    /// Lowercase hex SHA-256 of the system text.
    pub system_sha256: String,
    /// The JSON snapshot document.
    pub snapshot: String,
    /// When it was recorded, Unix milliseconds.
    pub created_at: i64,
}

/// Access to `session_prompt_snapshots`.
#[derive(Clone, Copy)]
pub struct PromptSnapshotStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
}

impl std::fmt::Debug for PromptSnapshotStore<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptSnapshotStore")
            .field("signed", &self.database.is_some())
            .finish()
    }
}

impl<'a> PromptSnapshotStore<'a> {
    /// A store over `pool`, unsigned: for the local SQLite database only (a
    /// hosted PostgreSQL pool sees no row through it).
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
        }
    }

    /// A store over `database` that runs each statement in the owning
    /// organization's signed tenant transaction, which hosted PostgreSQL's
    /// forced row-level security requires.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
        }
    }

    async fn begin_operation(&self, org_id: &str) -> Result<sqlx::Transaction<'a, Any>> {
        match self.database {
            Some(database) => database.begin_tenant_tx(org_id).await,
            None => Ok(self.pool.begin().await?),
        }
    }

    /// Record `snapshot` for its session unless one is already recorded.
    ///
    /// Answers whether this call wrote it. A session keeps the first snapshot
    /// it was assembled with: a relaunch of the same session must not replace
    /// the instructions it started under.
    pub async fn record(&self, snapshot: &StoredPromptSnapshot) -> Result<bool> {
        let mut tx = self.begin_operation(&snapshot.org_id).await?;
        let written = Self::record_on(tx.as_mut(), snapshot).await?;
        tx.commit().await?;
        Ok(written)
    }

    /// [`Self::record`] on `conn`, inside a transaction the caller owns: on
    /// hosted PostgreSQL, the owning organization's signed tenant transaction
    /// (`crate::Database::begin_tenant_tx`). A session placed on an
    /// organization's executor records its snapshot in the transaction that
    /// places it, so no placement exists without the prompt it was assembled
    /// with.
    pub async fn record_on(
        conn: &mut sqlx::AnyConnection,
        snapshot: &StoredPromptSnapshot,
    ) -> Result<bool> {
        let sql = portable_conn(
            conn,
            "INSERT INTO session_prompt_snapshots \
               (session_id, org_id, role, system_sha256, snapshot, created_at) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (session_id) DO NOTHING",
        );
        let result = sqlx::query(&sql)
            .bind(&snapshot.session_id)
            .bind(&snapshot.org_id)
            .bind(&snapshot.role)
            .bind(&snapshot.system_sha256)
            .bind(&snapshot.snapshot)
            .bind(snapshot.created_at)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// The snapshot recorded for `session_id` in `org_id`, if any.
    pub async fn get(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> Result<Option<StoredPromptSnapshot>> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT session_id, org_id, role, system_sha256, snapshot, created_at \
             FROM session_prompt_snapshots WHERE org_id = ? AND session_id = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
        row.map(|row| {
            Ok(StoredPromptSnapshot {
                session_id: row.try_get("session_id")?,
                org_id: row.try_get("org_id")?,
                role: row.try_get("role")?,
                system_sha256: row.try_get("system_sha256")?,
                snapshot: row.try_get("snapshot")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .transpose()
    }
}
