// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local task manager's workspace-removal obligations
//! (`specs/FS-Snapshots/Git-Based-Snapshots.md` § Cleanup, "Task session
//! worktrees").
//!
//! Backs the `session_workspace_cleanups` table introduced by
//! `20261031000200_session_workspace_cleanups.up.sql`: one row per task
//! session whose working copy the task manager prepared and must remove when
//! the session ends. The row is the write-ahead record of that obligation —
//! written before the prepared session is handed to the launcher, deleted only
//! after the removal succeeded — so a task manager that starts after a crash or
//! a daemon restart finds the worktrees its predecessor still owed.
//!
//! The row holds what `ah agent workspace cleanup` needs (the cleanup token and
//! the workspace path) plus the provider and working-copy mode the workspace
//! was prepared with, so the record reconstructs the task manager's in-memory
//! `WorkspacePrepareOutput` without a second lookup. Paths are stored as text
//! (`Path::to_string_lossy`), as the branch catalog stores them.
//!
//! The queries are portable across the local SQLite store and PostgreSQL
//! ([`crate::dialect::portable`]); the table carries no tenant column because
//! a local task manager's workspaces belong to the machine, not to an
//! organization.

use std::path::{Path, PathBuf};

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now;
use crate::dialect::portable;

const SELECT_COLUMNS: &str =
    "session_id, provider, working_copy, cleanup_token, exec_path, recorded_at";

/// One recorded obligation: the workspace a session's end must remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWorkspaceCleanup {
    /// The task session that owns the workspace.
    pub session_id: String,
    /// The snapshot provider that prepared it (`git`, …).
    pub provider: String,
    /// The working-copy mode it was prepared with (`worktree`, …).
    pub working_copy: String,
    /// The provider's cleanup token (`git:worktree:<sid>:<branch>`, …).
    pub cleanup_token: String,
    /// Where the workspace was created.
    pub exec_path: PathBuf,
    /// Database time the obligation was recorded at.
    pub recorded_at: String,
}

/// The fields of an obligation being recorded.
#[derive(Debug, Clone, Copy)]
pub struct NewSessionWorkspaceCleanup<'a> {
    pub session_id: &'a str,
    pub provider: &'a str,
    pub working_copy: &'a str,
    pub cleanup_token: &'a str,
    pub exec_path: &'a Path,
}

/// Record / list / discharge operations over `session_workspace_cleanups`.
pub struct SessionWorkspaceCleanupStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SessionWorkspaceCleanupStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record the obligation for `cleanup.session_id`, replacing an earlier
    /// record of the same session (a session id is prepared once; a replaced
    /// row means the earlier workspace was rolled back and a new one prepared).
    pub async fn record(&self, cleanup: NewSessionWorkspaceCleanup<'_>) -> Result<()> {
        let recorded_at = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO session_workspace_cleanups
                (session_id, provider, working_copy, cleanup_token, exec_path, recorded_at)
            VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT (session_id) DO UPDATE SET
                provider = excluded.provider,
                working_copy = excluded.working_copy,
                cleanup_token = excluded.cleanup_token,
                exec_path = excluded.exec_path,
                recorded_at = excluded.recorded_at
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(cleanup.session_id)
            .bind(cleanup.provider)
            .bind(cleanup.working_copy)
            .bind(cleanup.cleanup_token)
            .bind(cleanup.exec_path.to_string_lossy().as_ref())
            .bind(recorded_at)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// The recorded obligation of `session_id`, if any.
    pub async fn get(&self, session_id: &str) -> Result<Option<SessionWorkspaceCleanup>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM session_workspace_cleanups WHERE session_id = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(self.pool).await?;
        row.map(|row| Self::decode(&row)).transpose()
    }

    /// Every recorded obligation, oldest first.
    pub async fn list(&self) -> Result<Vec<SessionWorkspaceCleanup>> {
        let sql = format!(
            "SELECT {SELECT_COLUMNS} FROM session_workspace_cleanups ORDER BY recorded_at, session_id"
        );
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter().map(Self::decode).collect()
    }

    /// Discharge the obligation of `session_id` once its workspace is gone.
    /// Returns whether a record existed.
    pub async fn remove(&self, session_id: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            "DELETE FROM session_workspace_cleanups WHERE session_id = ?",
        )
        .await?;
        let result = sqlx::query(&sql).bind(session_id).execute(self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    fn decode(row: &sqlx::any::AnyRow) -> Result<SessionWorkspaceCleanup> {
        let exec_path: String = row.try_get("exec_path")?;
        Ok(SessionWorkspaceCleanup {
            session_id: row.try_get("session_id")?,
            provider: row.try_get("provider")?,
            working_copy: row.try_get("working_copy")?,
            cleanup_token: row.try_get("cleanup_token")?,
            exec_path: PathBuf::from(exec_path),
            recorded_at: row.try_get("recorded_at")?,
        })
    }
}
