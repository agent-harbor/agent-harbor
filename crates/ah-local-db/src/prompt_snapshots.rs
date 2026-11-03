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

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::portable;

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
#[derive(Debug, Clone, Copy)]
pub struct PromptSnapshotStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> PromptSnapshotStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record `snapshot` for its session unless one is already recorded.
    ///
    /// Answers whether this call wrote it. A session keeps the first snapshot
    /// it was assembled with: a relaunch of the same session must not replace
    /// the instructions it started under.
    pub async fn record(&self, snapshot: &StoredPromptSnapshot) -> Result<bool> {
        let sql = portable(
            self.pool,
            "INSERT INTO session_prompt_snapshots \
               (session_id, org_id, role, system_sha256, snapshot, created_at) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (session_id) DO NOTHING",
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(&snapshot.session_id)
            .bind(&snapshot.org_id)
            .bind(&snapshot.role)
            .bind(&snapshot.system_sha256)
            .bind(&snapshot.snapshot)
            .bind(snapshot.created_at)
            .execute(self.pool)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// The snapshot recorded for `session_id` in `org_id`, if any.
    pub async fn get(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> Result<Option<StoredPromptSnapshot>> {
        let sql = portable(
            self.pool,
            "SELECT session_id, org_id, role, system_sha256, snapshot, created_at \
             FROM session_prompt_snapshots WHERE org_id = ? AND session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(self.pool)
            .await?;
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
