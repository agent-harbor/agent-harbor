// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `chat_project_bindings` store.
//!
//! Pinned: a single network "project" (GitHub repo, GitLab project, JIRA
//! project, Linear team, Zulip stream, ...) is bound to exactly one
//! `(org_id, workspace_id)` pair while active.  See
//! `specs/External-Conversation-Routing.md` §"chat_project_bindings"
//! for the full design.
//!
//! GitHub-Channel M1 uses this as the *primary* binding lookup for
//! BoundedThread inbounds — every inbound `issue_comment` /
//! `pull_request_review_comment` / `discussion_comment` resolves
//! `(channel_type = "github", platform_project_id = <repo_id>)` here
//! before deciding whether to dispatch.
//!
//! The store runs on SQLite and on PostgreSQL (a hub on PostgreSQL builds it
//! on its main database): every statement passes through
//! [`ah_local_db::dialect::portable`], which numbers the placeholders for
//! PostgreSQL.

use ah_local_db::Database;
use ah_local_db::dialect::portable;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::sync::Arc;

/// One row in the `chat_project_bindings` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatProjectBinding {
    /// Auto-increment row id (assigned on insert).
    pub id: i64,
    /// Network identifier (`"github"`, `"gitlab"`, `"jira"`, ...).
    pub channel_type: String,
    /// Platform-side project / repo id (numeric / UUID).
    pub platform_project_id: String,
    /// Display-friendly path (`"owner/repo"`, JIRA `"PROJ"`, etc.) —
    /// updated by repo-rename / transfer webhooks (M2 wires this for
    /// GitHub).
    pub platform_project_path: Option<String>,
    /// Tenant the binding belongs to.
    pub org_id: String,
    /// Workspace the project routes to.
    pub workspace_id: String,
    /// AH user who established the binding (audit).
    pub bound_by_ah_user_id: String,
    /// RFC 3339 timestamp of binding.
    pub bound_at: String,
    /// RFC 3339 timestamp of revocation (or `None` while active).
    pub revoked_at: Option<String>,
}

impl ChatProjectBinding {
    /// True when the binding is currently routable (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// Parameters used to create a new binding row.
#[derive(Debug, Clone)]
pub struct CreateProjectBindingParams {
    /// Network identifier.
    pub channel_type: String,
    /// Platform-side project / repo id.
    pub platform_project_id: String,
    /// Optional display-friendly path.
    pub platform_project_path: Option<String>,
    /// Tenant id.
    pub org_id: String,
    /// Workspace id.
    pub workspace_id: String,
    /// AH user id of the binder.
    pub bound_by_ah_user_id: String,
}

/// Errors returned by [`ChatProjectBindingStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum ChatProjectBindingError {
    /// No row matches the lookup key.
    #[error("project binding not found")]
    NotFound,
    /// Underlying DB error.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// CRUD store for `chat_project_bindings`.
#[derive(Clone)]
pub struct ChatProjectBindingStore {
    db: Arc<Database>,
}

impl ChatProjectBindingStore {
    /// Construct a store backed by `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Insert a new active binding row.
    pub async fn create(
        &self,
        params: CreateProjectBindingParams,
    ) -> Result<ChatProjectBinding, ChatProjectBindingError> {
        let now = Utc::now().to_rfc3339();
        let sql = portable(
            self.db.pool(),
            r#"
            INSERT INTO chat_project_bindings
                (channel_type, platform_project_id, platform_project_path,
                 org_id, workspace_id, bound_by_ah_user_id, bound_at, revoked_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, NULL)
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(&params.channel_type)
            .bind(&params.platform_project_id)
            .bind(params.platform_project_path.as_deref())
            .bind(&params.org_id)
            .bind(&params.workspace_id)
            .bind(&params.bound_by_ah_user_id)
            .bind(&now)
            .execute(self.db.pool())
            .await?;

        self.get_active(&params.channel_type, &params.platform_project_id)
            .await?
            .ok_or(ChatProjectBindingError::NotFound)
    }

    /// Fetch the active binding for `(channel_type, platform_project_id)`,
    /// or `None`.
    pub async fn get_active(
        &self,
        channel_type: &str,
        platform_project_id: &str,
    ) -> Result<Option<ChatProjectBinding>, ChatProjectBindingError> {
        let sql = portable(
            self.db.pool(),
            r#"
            SELECT id, channel_type, platform_project_id, platform_project_path,
                   org_id, workspace_id, bound_by_ah_user_id, bound_at, revoked_at
            FROM chat_project_bindings
            WHERE channel_type = ? AND platform_project_id = ?
              AND revoked_at IS NULL
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(channel_type)
            .bind(platform_project_id)
            .fetch_optional(self.db.pool())
            .await?;
        Ok(row.map(row_to_binding))
    }

    /// Revoke the active binding for `(channel_type, platform_project_id)`.
    /// Used by M2's repository.transferred / installation_repositories.removed
    /// handlers; harmless to call when no active binding exists.
    pub async fn revoke(
        &self,
        channel_type: &str,
        platform_project_id: &str,
    ) -> Result<(), ChatProjectBindingError> {
        let now = Utc::now().to_rfc3339();
        let sql = portable(
            self.db.pool(),
            r#"
            UPDATE chat_project_bindings
            SET revoked_at = ?
            WHERE channel_type = ? AND platform_project_id = ?
              AND revoked_at IS NULL
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(&now)
            .bind(channel_type)
            .bind(platform_project_id)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }

    /// GitHub-Channel M2: alias for [`Self::revoke`] kept for readability
    /// at call sites that handle `installation_repositories.removed`.
    /// The numeric `platform_project_id` is the durable key; the display
    /// `platform_project_path` is a label that may change independently.
    pub async fn revoke_by_project_id(
        &self,
        channel_type: &str,
        platform_project_id: &str,
    ) -> Result<(), ChatProjectBindingError> {
        self.revoke(channel_type, platform_project_id).await
    }

    /// GitHub-Channel M2: update the display-friendly path column for the
    /// active binding identified by `(channel_type, platform_project_id)`.
    /// Used by `repository.renamed` / `repository.transferred` webhook
    /// handlers — the numeric project id is durable across these events,
    /// only the display path changes.  No-op when no active binding
    /// exists.
    pub async fn update_path(
        &self,
        channel_type: &str,
        platform_project_id: &str,
        new_path: &str,
    ) -> Result<(), ChatProjectBindingError> {
        let sql = portable(
            self.db.pool(),
            r#"
            UPDATE chat_project_bindings
            SET platform_project_path = ?
            WHERE channel_type = ? AND platform_project_id = ?
              AND revoked_at IS NULL
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(new_path)
            .bind(channel_type)
            .bind(platform_project_id)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }
}

fn row_to_binding(row: sqlx::any::AnyRow) -> ChatProjectBinding {
    ChatProjectBinding {
        id: row.try_get::<i64, _>("id").unwrap_or(0),
        channel_type: row.try_get("channel_type").unwrap_or_default(),
        platform_project_id: row.try_get("platform_project_id").unwrap_or_default(),
        platform_project_path: row.try_get("platform_project_path").ok(),
        org_id: row.try_get("org_id").unwrap_or_default(),
        workspace_id: row.try_get("workspace_id").unwrap_or_default(),
        bound_by_ah_user_id: row.try_get("bound_by_ah_user_id").unwrap_or_default(),
        bound_at: row.try_get("bound_at").unwrap_or_default(),
        revoked_at: row.try_get("revoked_at").ok(),
    }
}
