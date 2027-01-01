// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database models and persistence operations.
//!
//! This module contains database record types and their corresponding store types
//! for persisting Agent Harbor state. Key entities include:
//!
//! - [`TaskRecord`]: First-class Task entity representing the user's unit of work.
//!   Tasks can contain multiple sessions and are the primary user-facing entity.
//! - [`SessionRecord`]: Agent sessions that belong to tasks. A session is a single
//!   agent execution within a task.
//! - [`FeedbackRequestRecord`]: Human feedback requests associated with tasks.
//!
//! Note: Loop-specific state (strategy, iteration, phase) is NOT stored in the
//! database. The loop driver manages its own state in files (e.g., `.ah/loop-state.json`).

use serde::{Deserialize, Serialize};
use sqlx::{Any, AnyPool, Row};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;

use crate::dialect::{portable, portable_conn};

async fn tenant_id_bind_expression(pool: &AnyPool) -> crate::Result<&'static str> {
    if crate::db_time::backend_is_postgres(pool).await? {
        Ok("CAST(? AS UUID)")
    } else {
        Ok("?")
    }
}

async fn json_bind_expression(pool: &AnyPool) -> crate::Result<&'static str> {
    if crate::db_time::backend_is_postgres(pool).await? {
        Ok("CAST(? AS JSONB)")
    } else {
        Ok("?")
    }
}

// =============================================================================
// Task Types
// =============================================================================

/// Unique identifier for a task (UUID format).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(pub String);

impl TaskId {
    /// Create a new random task ID.
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }

    /// Create a task ID from a string.
    pub fn from_string(s: impl Into<String>) -> Self {
        Self(s.into())
    }
}

impl Default for TaskId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for TaskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AsRef<str> for TaskId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Database model for tasks.
///
/// A task is the primary user-facing entity in Agent Harbor. It represents
/// the user's original request and can contain multiple sessions. Tasks are
/// displayed in the UI and correspond to what the user asked for.
///
/// Note: Loop-specific state (strategy, iteration, phase) is NOT stored here.
/// The loop driver manages that state in files (e.g., `.ah/loop-state.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    /// Unique task identifier (UUID format)
    pub id: TaskId,
    /// User's original prompt/request
    pub prompt: String,
    /// Path to workspace directory for this task
    pub workspace_path: Option<String>,
    /// Task status: pending, running, paused, completed, failed, cancelled
    pub status: String,
    /// Timestamp when this task was created (ISO 8601 format)
    pub created_at: String,
    /// Timestamp when this task was last updated (ISO 8601 format)
    pub updated_at: String,
    /// The authenticated platform user that created (and therefore owns) this
    /// task. `None` for tasks created outside an authenticated platform context
    /// (OSS/local use). This is the session → user attribution join key that the
    /// Platform-Analytics per-user metrics (PM0) are built on: a task's sessions
    /// inherit their owning user from here.
    pub created_by_user_id: Option<String>,
}

/// Parameters for creating a new task.
#[derive(Debug, Clone)]
pub struct CreateTaskParams {
    /// Optional ID (if not provided, one will be generated).
    /// Primarily used for testing to create tasks with known IDs.
    pub id: Option<TaskId>,
    /// User's original prompt/request
    pub prompt: String,
    /// Path to workspace directory for this task
    pub workspace_path: Option<String>,
    /// The authenticated platform user that owns this task (session → user
    /// attribution). `None` outside an authenticated platform context.
    pub created_by_user_id: Option<String>,
}

/// Parameters for updating a task.
#[derive(Debug, Clone, Default)]
pub struct UpdateTaskParams {
    /// New status
    pub status: Option<String>,
    /// New workspace path
    pub workspace_path: Option<String>,
}

/// Filter options for listing tasks.
#[derive(Debug, Clone, Default)]
pub struct TaskFilter {
    /// Filter by status
    pub status: Option<String>,
    /// Filter by workspace path prefix
    pub workspace_path_prefix: Option<String>,
    /// Maximum number of results to return
    pub limit: Option<i64>,
    /// Number of results to skip (for pagination)
    pub offset: Option<i64>,
}

// =============================================================================
// Task Store
// =============================================================================

/// Database operations for tasks.
///
/// Provides CRUD operations and query methods for TaskRecord entities.
/// Tasks are the primary user-facing entity - the user's unit of work.
///
/// All operations are automatically scoped to the tenant specified in TenantContext.
pub struct TaskStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    tenant: &'a crate::tenant::TenantContext,
    /// Active team sub-scope (Org-Team OT4). `None` ⇒ org-level: `list` returns
    /// every row in the org (today's behavior) and `create` leaves `team_id`
    /// NULL. `Some(team)` ⇒ `list` narrows to `team_id = team OR team_id IS NULL`
    /// (the team's rows plus org-level rows) and `create` stamps the team.
    team: Option<crate::tenant::TeamId>,
}

impl<'a> TaskStore<'a> {
    /// Create a new TaskStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            database: None,
            tenant,
            team: None,
        }
    }

    /// Construct a request-scoped store from a typed database. In hosted
    /// PostgreSQL this is the only constructor that can establish the signed
    /// org context; [`Self::new`] remains for explicit SQLite/local and worker
    /// call sites.
    pub fn for_database(
        database: &'a crate::Database,
        tenant: &'a crate::tenant::TenantContext,
    ) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            tenant,
            team: None,
        }
    }

    /// Refine this store to an active team sub-scope (Org-Team OT4).
    ///
    /// The org isolation (`TenantContext`) is unchanged; the team is a nullable
    /// intra-org refinement. `None` preserves org-level behavior.
    pub fn with_team(mut self, team: Option<crate::tenant::TeamId>) -> Self {
        self.team = team;
        self
    }

    /// Mirror the authenticated platform organization into the product tenant
    /// root before creating product-owned task/session rows. Hosted auth remains
    /// authoritative; this row supplies the legacy schema's UUID foreign key.
    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        if let Some(database) = self.database {
            database.begin_tenant_tx(self.tenant.org_id().as_str()).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    async fn ensure_tenant_row_on(&self, conn: &mut sqlx::AnyConnection) -> crate::Result<()> {
        let id = self.tenant.org_id().as_str();
        let id_expression = if crate::db_time::conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let template = format!(
            "INSERT INTO orgs (id, name, slug, status) \
             VALUES ({id_expression}, ?, ?, 'active') ON CONFLICT(id) DO NOTHING"
        );
        let sql = portable_conn(conn, &template);
        let label = format!("Platform organization {id}");
        let slug = format!("platform-{id}");
        sqlx::query(&sql).bind(id).bind(label).bind(slug).execute(&mut *conn).await?;
        Ok(())
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        id: &TaskId,
    ) -> crate::Result<Option<TaskRecord>> {
        let team_clause = if self.team.is_some() {
            " AND (team_id = ? OR team_id IS NULL)"
        } else {
            ""
        };
        let sql = portable_conn(
            conn,
            &format!(
                r#"
            SELECT id, prompt, workspace_path, status, created_at, updated_at, created_by_user_id
            FROM tasks WHERE id = ? AND CAST(org_id AS TEXT) = ?{team_clause}
            "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(&id.0).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let row = query.fetch_optional(&mut *conn).await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    /// Record the channel a task arrived on (`specs/Communication-Channels.md`
    /// § "Channel Symmetry").
    ///
    /// `origin` is the JSON `ChannelOrigin` the creating surface declared. It
    /// is written once, right after the task row, and every feedback request
    /// the task raises copies it. Returns an error when no task of this
    /// tenant has `id`.
    pub async fn set_origin(&self, id: &TaskId, origin: &serde_json::Value) -> crate::Result<()> {
        let origin_json = serde_json::to_string(origin)?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE tasks SET origin = {json_expression} \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ?"
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(&origin_json)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::generic(format!(
                "Cannot record the origin of task {}: no such task",
                id.0
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// The channel a task arrived on, as recorded by [`Self::set_origin`].
    /// `None` when the task does not exist or predates recorded origins.
    pub async fn origin(&self, id: &TaskId) -> crate::Result<Option<serde_json::Value>> {
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let projection = if is_postgres {
            "CAST(origin AS TEXT)"
        } else {
            "origin"
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {projection} AS origin FROM tasks \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let origin: Option<String> = row.try_get(0)?;
        origin.map(|text| serde_json::from_str(&text)).transpose().map_err(Into::into)
    }

    /// Record the launch envelope a task's sub-sessions run with
    /// (`CreateTaskRequest.subSessionLaunch`, as JSON).
    ///
    /// Written once, right after the task row, by the create-task handler that
    /// validated it. The executor reads it back ([`Self::sub_session_launch`])
    /// every time it launches a session of the task, so the envelope survives a
    /// daemon restart. Returns an error when no task of this tenant has `id`.
    pub async fn set_sub_session_launch(
        &self,
        id: &TaskId,
        envelope: &serde_json::Value,
    ) -> crate::Result<()> {
        let envelope_json = serde_json::to_string(envelope)?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE tasks SET sub_session_launch = {json_expression} \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ?"
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(&envelope_json)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::generic(format!(
                "Cannot record the sub-session launch envelope of task {}: no such task",
                id.0
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// The launch envelope recorded by [`Self::set_sub_session_launch`].
    /// `None` when the task does not exist or declared no envelope.
    pub async fn sub_session_launch(
        &self,
        id: &TaskId,
    ) -> crate::Result<Option<serde_json::Value>> {
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let projection = if is_postgres {
            "CAST(sub_session_launch AS TEXT)"
        } else {
            "sub_session_launch"
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {projection} AS sub_session_launch FROM tasks \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let envelope: Option<String> = row.try_get(0)?;
        envelope.map(|text| serde_json::from_str(&text)).transpose().map_err(Into::into)
    }

    /// Create a new task and return the created record.
    ///
    /// The task is automatically assigned to the tenant from the TenantContext.
    pub async fn create(&self, params: &CreateTaskParams) -> crate::Result<TaskRecord> {
        let id = params.id.clone().unwrap_or_default();
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let mut tx = self.begin_operation().await?;
        self.ensure_tenant_row_on(tx.as_mut()).await?;
        let tenant_id_expression = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let template = format!(
            r#"
            INSERT INTO tasks (id, org_id, team_id, prompt, workspace_path, status, created_at, updated_at, created_by_user_id)
            VALUES (?, {tenant_id_expression}, ?, ?, ?, 'pending', ?, ?, ?)
            "#
        );

        let sql = portable_conn(tx.as_mut(), &template);
        sqlx::query(&sql)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .bind(self.team.as_ref().map(|t| t.as_str()))
            .bind(&params.prompt)
            .bind(&params.workspace_path)
            .bind(&now)
            .bind(&now)
            .bind(&params.created_by_user_id)
            .execute(tx.as_mut())
            .await?;
        let created = self
            .get_on(tx.as_mut(), &id)
            .await?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve created task"))?;
        tx.commit().await?;
        Ok(created)
    }

    /// Get a task by its ID.
    ///
    /// Only returns the task if it belongs to the current tenant.
    /// Returns None if the task doesn't exist or belongs to a different tenant.
    pub async fn get(&self, id: &TaskId) -> crate::Result<Option<TaskRecord>> {
        let mut tx = self.begin_operation().await?;
        let record = self.get_on(tx.as_mut(), id).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Return the task's authoritative nullable owning-team scope.
    ///
    /// The outer `Option` is absent when the task is not present in this
    /// tenant. `Some(None)` is an explicitly org-level task, while
    /// `Some(Some(team))` is team-owned. Callers creating child resources use
    /// this distinction to preserve ownership instead of silently widening a
    /// team task to the whole organization.
    pub async fn team_scope(
        &self,
        id: &TaskId,
    ) -> crate::Result<Option<Option<crate::tenant::TeamId>>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT CAST(team_id AS TEXT)
            FROM tasks WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        let row = sqlx::query_scalar::<_, Option<String>>(&sql)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?;
        let scope = row
            .map(|team_id| {
                team_id.map(crate::tenant::TeamId::new).transpose().map_err(|error| {
                    crate::Error::generic(format!("invalid task team_id: {error}"))
                })
            })
            .transpose()?;
        tx.commit().await?;
        Ok(scope)
    }

    /// The catalog workspace (`ws_<ULID>`) task `id` runs for, as task
    /// creation recorded it (`tasks.workspace_uid`, WA1): `None` when the task
    /// is not the tenant's or names no workspace. The spend dispatch gate
    /// reads it to find the workspace whose circuit breaker the task's work
    /// is weighed against (`specs/Spend-Circuit-Breakers.md`
    /// §"Workspace-Template Circuit Breaker").
    pub async fn workspace_uid(&self, id: &TaskId) -> crate::Result<Option<String>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT workspace_uid FROM tasks WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let uid = sqlx::query_scalar::<_, Option<String>>(&sql)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?
            .flatten()
            .filter(|uid| !uid.is_empty());
        tx.commit().await?;
        Ok(uid)
    }

    /// The department key of every team-owned task of the tenant: the slug of
    /// the task's owning team, keyed by task id.
    ///
    /// A department's spend caps are written `[spend.departments.<slug>]`
    /// (`specs/Spend-Circuit-Breakers.md` §"Declarative Budget Configuration")
    /// and the spend ledger keys the department scope by that same slug, while
    /// a task stores its team by id. One query maps every task, so a dispatch
    /// that weighs the in-flight work of the whole organization does not look
    /// each task's team up on its own. An org-level task is absent.
    pub async fn department_keys(&self) -> crate::Result<HashMap<String, String>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT CAST(k.id AS TEXT), t.slug
            FROM tasks k
            JOIN teams t ON CAST(t.id AS TEXT) = CAST(k.team_id AS TEXT)
            WHERE CAST(k.org_id AS TEXT) = ? AND k.team_id IS NOT NULL
            "#,
        );
        let rows = sqlx::query_as::<_, (String, String)>(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(rows.into_iter().collect())
    }

    /// Update a task with the given parameters.
    ///
    /// Only updates the task if it belongs to the current tenant.
    /// Returns an error if the task doesn't exist or belongs to a different tenant.
    pub async fn update(
        &self,
        id: &TaskId,
        params: &UpdateTaskParams,
    ) -> crate::Result<TaskRecord> {
        let mut tx = self.begin_operation().await?;
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        // Make the write the transaction's first statement. In SQLite WAL mode,
        // reading before acquiring the writer lock can make a concurrent commit
        // invalidate this transaction's snapshot; promoting it to a writer then
        // fails immediately with SQLITE_BUSY_SNAPSHOT (extended code 517),
        // regardless of the configured busy timeout.
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE tasks
            SET status = COALESCE(?, status),
                workspace_path = COALESCE(?, workspace_path),
                updated_at = ?
            WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(params.status.as_deref())
            .bind(params.workspace_path.as_deref())
            .bind(&now)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(crate::Error::generic(format!("Task {} not found", id)));
        }
        let updated = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve updated task"))?;
        tx.commit().await?;
        Ok(updated)
    }

    /// Settle only the status observed by the reconciler. An intervening
    /// operator/driver transition wins over this stale computation.
    pub async fn compare_and_set_status(
        &self,
        id: &TaskId,
        expected: &str,
        status: &str,
    ) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE tasks SET status = ?, updated_at = ? WHERE id = ? AND CAST(org_id AS TEXT) = ? AND status = ?",
        );
        let result = sqlx::query(&sql)
            .bind(status)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .bind(expected)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// List tasks with optional filtering.
    ///
    /// Only returns tasks belonging to the current tenant.
    pub async fn list(&self, filter: &TaskFilter) -> crate::Result<Vec<TaskRecord>> {
        let mut tx = self.begin_operation().await?;
        let mut sql = String::from(
            "SELECT id, prompt, workspace_path, status, created_at, updated_at, created_by_user_id \
             FROM tasks WHERE CAST(org_id AS TEXT) = ?",
        );

        // Org-Team OT4 active-team sub-scope: when a team is active, narrow to the
        // team's rows plus org-level (team_id IS NULL) rows visible to operators.
        if self.team.is_some() {
            sql.push_str(" AND (team_id = ? OR team_id IS NULL)");
        }

        if filter.status.is_some() {
            sql.push_str(" AND status = ?");
        }

        if filter.workspace_path_prefix.is_some() {
            sql.push_str(" AND workspace_path LIKE ?");
        }

        sql.push_str(" ORDER BY created_at DESC");

        // LIMIT/OFFSET cannot use prepared statement parameters (database limitation)
        // Validate explicitly to prevent SQL injection
        if let Some(limit) = filter.limit {
            if !(0..=10000).contains(&limit) {
                return Err(crate::Error::generic("Invalid limit value"));
            }
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        if let Some(offset) = filter.offset {
            if offset < 0 {
                return Err(crate::Error::generic("Invalid offset value"));
            }
            sql.push_str(&format!(" OFFSET {}", offset));
        }

        let sql = portable_conn(tx.as_mut(), &sql);
        let mut query = sqlx::query(&sql);

        // Bind org_id first (corresponds to WHERE org_id = ?)
        query = query.bind(self.tenant.org_id().as_str());

        // Bind the active team (corresponds to the OT4 team sub-scope clause).
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str().to_string());
        }

        if let Some(ref status) = filter.status {
            query = query.bind(status);
        }
        if let Some(ref prefix) = filter.workspace_path_prefix {
            query = query.bind(format!("{}%", prefix));
        }

        let rows = query.fetch_all(tx.as_mut()).await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// Delete a task by its ID.
    ///
    /// Only deletes the task if it belongs to the current tenant.
    /// Silently succeeds (0 rows affected) if the task doesn't exist or belongs to a different tenant.
    pub async fn delete(&self, id: &TaskId) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM tasks WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        sqlx::query(&sql)
            .bind(&id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Get all sessions belonging to a task.
    ///
    /// Only returns sessions if the task belongs to the current tenant.
    pub async fn get_sessions(&self, task_id: &TaskId) -> crate::Result<Vec<SessionRecord>> {
        let mut tx = self.begin_operation().await?;
        let team_clause = if self.team.is_some() {
            " AND (team_id = ? OR team_id IS NULL)"
        } else {
            ""
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            SELECT id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                   forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                   starting_point_selection_kind, starting_point_artifact_identity,
                   starting_point_fallback_reason,
                   associated_account, associated_provider, account_lineage,
                   effective_allowed_providers, effective_allowed_accounts,
                   history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                   workspace_facts
            FROM sessions WHERE task_id = ? AND CAST(org_id AS TEXT) = ?{team_clause}
            ORDER BY started_at ASC
            "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(&task_id.0).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let rows = query.fetch_all(tx.as_mut()).await?;
        let result = rows.iter().map(SessionStore::map_row).collect::<crate::Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(result)
    }

    /// Count sessions grouped by task for the current tenant in a single query.
    ///
    /// Returns a map from `task_id` to its session count. The task-list endpoint
    /// uses this to avoid an N+1 `get_sessions` query per task, which made
    /// `GET /api/v1/tasks` scale linearly in DB round-trips with the number of
    /// tasks (the AgentHarbor loop driver registers a task per phase/iteration,
    /// so a single user task can accumulate hundreds of rows).
    pub async fn session_counts(&self) -> crate::Result<HashMap<String, i64>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT task_id, COUNT(*) AS session_count
            FROM sessions
            WHERE CAST(org_id AS TEXT) = ? AND task_id IS NOT NULL
            GROUP BY task_id
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;

        let mut counts = std::collections::HashMap::with_capacity(rows.len());
        for row in rows {
            let task_id: String = row.try_get(0)?;
            let count: i64 = row.try_get(1)?;
            counts.insert(task_id, count);
        }
        tx.commit().await?;
        Ok(counts)
    }

    /// List session ids grouped by task for the current tenant in a single query.
    ///
    /// This supports task-list projections that need to expose complete
    /// loop-state session topology without issuing one `list_by_task` query per
    /// task row.
    pub async fn session_ids_by_task(&self) -> crate::Result<HashMap<String, Vec<String>>> {
        Ok(self
            .session_records_by_task()
            .await?
            .into_iter()
            .map(|(task_id, records)| {
                (
                    task_id,
                    records.into_iter().map(|record| record.id).collect(),
                )
            })
            .collect())
    }

    /// List complete session lifecycle rows grouped by task in one scoped query.
    ///
    /// Task collection projections use these rows as their persisted baseline
    /// before applying newer in-memory and event-derived state. Returning the
    /// lifecycle fields together prevents an ID query followed by one lookup
    /// per session.
    pub async fn session_records_by_task(
        &self,
    ) -> crate::Result<HashMap<String, Vec<SessionRecord>>> {
        let mut tx = self.begin_operation().await?;
        let team_clause = if self.team.is_some() {
            " AND (team_id = ? OR team_id IS NULL)"
        } else {
            ""
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            SELECT id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                   forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                   starting_point_selection_kind, starting_point_artifact_identity,
                   starting_point_fallback_reason,
                   associated_account, associated_provider, account_lineage,
                   effective_allowed_providers, effective_allowed_accounts,
                   history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                   workspace_facts
            FROM sessions
            WHERE CAST(org_id AS TEXT) = ? AND task_id IS NOT NULL{team_clause}
            ORDER BY task_id ASC, id ASC
            "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let rows = query.fetch_all(tx.as_mut()).await?;

        let mut records_by_task: HashMap<String, Vec<SessionRecord>> = HashMap::new();
        for row in rows {
            let record = SessionStore::map_row(&row)?;
            if let Some(task_id) = record.task_id.clone() {
                records_by_task.entry(task_id).or_default().push(record);
            }
        }
        tx.commit().await?;
        Ok(records_by_task)
    }

    /// Helper function to map a database row to a TaskRecord.
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<TaskRecord> {
        Ok(TaskRecord {
            id: TaskId(row.try_get(0)?),
            prompt: row.try_get(1)?,
            workspace_path: row.try_get(2)?,
            status: row.try_get(3)?,
            created_at: row.try_get(4)?,
            updated_at: row.try_get(5)?,
            created_by_user_id: row.try_get(6)?,
        })
    }
}

/// Database model for repositories.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoRecord {
    pub id: i64,
    pub vcs: String,
    pub root_path: Option<String>,
    pub remote_url: Option<String>,
    pub default_branch: Option<String>,
    pub created_at: String,
}

/// Database model for workspaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub id: i64,
    pub name: String,
    pub external_id: Option<String>,
    pub created_at: String,
}

/// Database model for agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRecord {
    pub id: i64,
    pub name: String,
    pub version: String,
    pub metadata: Option<String>,
}

/// Database model for runtimes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeRecord {
    pub id: i64,
    pub type_: String, // `type` is a keyword in Rust
    pub devcontainer_path: Option<String>,
    pub metadata: Option<String>,
}

/// Database model for sessions.
///
/// A session represents a single agent execution within a task. Sessions track
/// agent state, workspace, and execution lifecycle. Multiple sessions can belong
/// to a single task (e.g., implementation, review, supervisor sessions in the
/// long-horizon loop).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    /// Reference to parent Task (nullable for backwards compatibility)
    pub task_id: Option<String>,
    pub role: Option<String>,
    pub project_id: Option<String>,
    pub repo_id: Option<i64>,
    pub workspace_id: Option<i64>,
    pub agent_id: Option<i64>,
    pub runtime_id: Option<i64>,
    pub multiplexer_kind: Option<String>,
    pub mux_session: Option<String>,
    pub mux_window: Option<i64>,
    pub pane_left: Option<String>,
    pub pane_right: Option<String>,
    pub pid_agent: Option<i64>,
    pub status: String,
    pub log_path: Option<String>,
    pub workspace_path: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub agent_config: Option<String>,
    pub runtime_config: Option<String>,
    /// JSON array of parent session IDs for DAG topology.
    pub parent_session_ids: Option<String>,
    pub continues_from: Option<String>,
    pub forked_from_session_id: Option<String>,
    pub forked_from_moment_id: Option<String>,
    pub forked_from_snapshot_id: Option<String>,
    pub agentharborfs_branch_id: Option<String>,
    pub base_snapshot_id: Option<String>,
    pub head_snapshot_id: Option<String>,
    pub starting_point_selection_kind: Option<String>,
    pub starting_point_artifact_identity: Option<String>,
    pub starting_point_fallback_reason: Option<String>,
    /// The account the session is durably bound to (`RAR-AREQ6`): an Agent
    /// Harbor account label, never credential material. Preserved across fork,
    /// crash restore and `switch-os` migration so the session keeps hitting
    /// its account's warm prompt cache. `None` for a session on ambient or
    /// custom-endpoint credentials.
    #[serde(default)]
    pub associated_account: Option<String>,
    /// The bound account's upstream provider (`anthropic`, `openai`, ...).
    #[serde(default)]
    pub associated_provider: Option<String>,
    /// Every account binding the session has had, oldest first.
    #[serde(default)]
    pub account_lineage: Vec<ah_domain_types::AccountLineageEntry>,
    /// $\text{EffectiveProviders}(S)$ over the session's governed
    /// repositories; `None` when unrestricted.
    #[serde(default)]
    pub effective_allowed_providers: Option<Vec<String>>,
    /// $\text{EffectiveAccounts}(S)$ over the session's governed
    /// repositories; `None` when unrestricted.
    #[serde(default)]
    pub effective_allowed_accounts: Option<Vec<String>>,
    /// $\text{GovernedRepos}(S)$: the cumulative set of repositories whose
    /// code is in the session's transcript, which a fork or resume inherits.
    #[serde(default)]
    pub history_exposed_repositories: Vec<String>,
    /// The session's user-set priority (`specs/Inbox-Prioritization.md`,
    /// Session Priority). Stored as its lower-case spelling; rows written
    /// before the column existed read as `normal`.
    #[serde(default)]
    pub priority: ah_domain_types::SessionPriority,
    /// The front-end the session was started from (`specs/Session-Lifecycle.md`
    /// § Every Session on the Lifecycle Feed, FES-AREQ10), written with the
    /// row and never changed: a lifecycle upsert keeps the stored one. Rows
    /// written before the column existed read `unknown`.
    #[serde(default)]
    pub origin_front_end: ah_domain_types::OriginFrontEnd,
    /// SDS7: the data sources whose content is in the session's transcript,
    /// each with the LLM governance it imposed; only ever grows, and only
    /// through [`SessionStore::record_data_source_read`] and the affinity
    /// writes (a lifecycle upsert never changes it).
    #[serde(default)]
    pub governing_data_sources: Vec<ah_domain_types::DataSourceGovernance>,
    /// The workspace facts of the session's launch (the repositories the
    /// workspace includes, and whether the session's view is a subset of
    /// it), recorded beside the exposure set and not in it
    /// (`specs/Credentials-Management.md`, "What the record holds, and how it
    /// grows"). `None` until a launch records them. Written with the affinity
    /// ([`SessionStore::record_account_affinity`],
    /// [`SessionStore::record_workspace_facts`], an upsert that carries them);
    /// a write that carries none keeps the row's.
    #[serde(default)]
    pub workspace_facts: Option<ah_domain_types::WorkspaceFacts>,
}

impl SessionRecord {
    /// A session row with only its identity, status and start time set; every
    /// optional column is empty and the session has no account affinity.
    pub fn new(
        id: impl Into<String>,
        status: impl Into<String>,
        started_at: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            task_id: None,
            role: None,
            project_id: None,
            repo_id: None,
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: None,
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: status.into(),
            log_path: None,
            workspace_path: None,
            started_at: started_at.into(),
            ended_at: None,
            agent_config: None,
            runtime_config: None,
            parent_session_ids: None,
            continues_from: None,
            forked_from_session_id: None,
            forked_from_moment_id: None,
            forked_from_snapshot_id: None,
            agentharborfs_branch_id: None,
            base_snapshot_id: None,
            head_snapshot_id: None,
            starting_point_selection_kind: None,
            starting_point_artifact_identity: None,
            starting_point_fallback_reason: None,
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: None,
            effective_allowed_accounts: None,
            history_exposed_repositories: Vec::new(),
            priority: ah_domain_types::SessionPriority::default(),
            origin_front_end: ah_domain_types::OriginFrontEnd::default(),
            governing_data_sources: Vec::new(),
            workspace_facts: None,
        }
    }

    /// The session's account affinity, as one value.
    pub fn account_affinity(&self) -> ah_domain_types::SessionAccountAffinity {
        ah_domain_types::SessionAccountAffinity {
            associated_account: self.associated_account.clone(),
            associated_provider: self.associated_provider.clone(),
            account_lineage: self.account_lineage.clone(),
            effective_allowed_providers: self.effective_allowed_providers.clone(),
            effective_allowed_accounts: self.effective_allowed_accounts.clone(),
            history_exposed_repositories: self.history_exposed_repositories.clone(),
            governing_data_sources: self.governing_data_sources.clone(),
            workspace_facts: self.workspace_facts.clone(),
        }
    }

    /// Replace the session's account affinity.
    pub fn set_account_affinity(&mut self, affinity: ah_domain_types::SessionAccountAffinity) {
        self.associated_account = affinity.associated_account;
        self.associated_provider = affinity.associated_provider;
        self.account_lineage = affinity.account_lineage;
        self.effective_allowed_providers = affinity.effective_allowed_providers;
        self.effective_allowed_accounts = affinity.effective_allowed_accounts;
        self.history_exposed_repositories = affinity.history_exposed_repositories;
        self.governing_data_sources = affinity.governing_data_sources;
        self.workspace_facts = affinity.workspace_facts;
    }
}

/// The session statuses in which a session holds a slot on its
/// `associated_account` for live concurrency accounting: launching
/// (`provisioning`), `Live` (`running`) and `Resuming`. Parked (`paused`,
/// i.e. `Dormant`), stopped and terminal sessions run no process on the
/// account.
pub const LIVE_ACCOUNT_SESSION_STATUSES: &[&str] = &["provisioning", "running", "resuming"];

/// FHA-M9 (G2): a session that ends loses its executor route row in the same
/// transaction as its status, so a route never outlives its session
/// (`specs/Durable-Execution-State-and-HA.md` § 4, "Route rows name a
/// session's executor").
///
/// Only a hub that keeps route rows in the session's own database does this
/// (`keeps_hub_routes`, [`SessionStore::keeps_hub_routes`]): the daemon's
/// SQLite file or a single-owner PostgreSQL hub. A hosted database has no
/// route rows and the request login holds no privilege on them (SEC-890), so
/// there it does nothing.
async fn forget_route_when_ended(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    status: &str,
    keeps_hub_routes: bool,
) -> crate::Result<()> {
    if !keeps_hub_routes {
        return Ok(());
    }
    let ended = crate::task_operations::TERMINAL_SESSION_STATUSES
        .split(',')
        .any(|quoted| quoted.trim().trim_matches('\'') == status);
    if ended {
        crate::ExecutorSessionRouteStore::delete_on(conn, session_id).await?;
    }
    Ok(())
}

/// The `sessions` columns that make up a session's account affinity.
const SESSION_AFFINITY_COLUMNS: &str = "associated_account, associated_provider, account_lineage, \
     effective_allowed_providers, effective_allowed_accounts, history_exposed_repositories, \
     governing_data_sources, workspace_facts";

/// SDS7: refuse an affinity whose bound account (on `provider`, else its
/// recorded provider) falls outside a data source in its governing set.
///
/// Only the data-source part is checked here: the repository policy is the
/// launch and switcher's to enforce, and its provider spellings predate this
/// gate. The governing set is the one this crate owns and must never be
/// bypassed by a write.
fn refuse_binding_outside_governing_sources(
    affinity: &ah_domain_types::SessionAccountAffinity,
    provider: Option<&str>,
) -> crate::Result<()> {
    let Some(account) = affinity.associated_account.as_deref() else {
        return Ok(());
    };
    let provider = provider.or(affinity.associated_provider.as_deref());
    match affinity
        .governing_data_sources
        .iter()
        .find(|governance| !governance.permits(Some(account), provider))
    {
        None => Ok(()),
        Some(governance) => Err(crate::Error::DataSourcePolicy(
            ah_domain_types::DisjointDataSourcePolicy {
                source: governance.source.clone(),
                reason: ah_domain_types::DisjointDataSourceReason::AccountOutsideSource {
                    account: account.to_string(),
                    provider: provider.map(str::to_owned),
                },
            },
        )),
    }
}

/// Decode the [`SESSION_AFFINITY_COLUMNS`] of a row.
fn affinity_from_row(
    row: &sqlx::any::AnyRow,
) -> crate::Result<ah_domain_types::SessionAccountAffinity> {
    Ok(ah_domain_types::SessionAccountAffinity {
        associated_account: row.try_get("associated_account")?,
        associated_provider: row.try_get("associated_provider")?,
        account_lineage: decode_json_list(row.try_get("account_lineage")?, "account_lineage")?,
        effective_allowed_providers: decode_optional_json_list(
            row.try_get("effective_allowed_providers")?,
            "effective_allowed_providers",
        )?,
        effective_allowed_accounts: decode_optional_json_list(
            row.try_get("effective_allowed_accounts")?,
            "effective_allowed_accounts",
        )?,
        history_exposed_repositories: decode_json_list(
            row.try_get("history_exposed_repositories")?,
            "history_exposed_repositories",
        )?,
        governing_data_sources: decode_json_list(
            row.try_get("governing_data_sources")?,
            "governing_data_sources",
        )?,
        workspace_facts: decode_workspace_facts(row.try_get("workspace_facts")?)?,
    })
}

/// Encode a list column (`account_lineage`, `history_exposed_repositories`) as
/// its JSON array text.
/// Whether the RFC 3339 instant `started_at` is later than `instant`. Rows and
/// callers write either `+00:00` or `Z` offsets, so the two are compared as
/// times, not as strings. A value that does not parse is taken as not later,
/// which leaves the caller's write as it was before this check existed.
fn started_after(started_at: &str, instant: &str) -> bool {
    match (
        chrono::DateTime::parse_from_rfc3339(started_at),
        chrono::DateTime::parse_from_rfc3339(instant),
    ) {
        (Ok(started), Ok(instant)) => started > instant,
        _ => false,
    }
}

fn encode_json_list<T: Serialize>(items: &[T]) -> crate::Result<String> {
    Ok(serde_json::to_string(items)?)
}

/// Encode the nullable `workspace_facts` column: `NULL` when no launch
/// recorded them, else the facts' JSON object.
fn encode_workspace_facts(
    facts: Option<&ah_domain_types::WorkspaceFacts>,
) -> crate::Result<Option<String>> {
    Ok(facts.map(serde_json::to_string).transpose()?)
}

/// Decode the nullable `workspace_facts` column (`NULL`: not recorded);
/// malformed JSON is an error naming the column.
fn decode_workspace_facts(
    raw: Option<String>,
) -> crate::Result<Option<ah_domain_types::WorkspaceFacts>> {
    match raw.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(text) => serde_json::from_str(text).map(Some).map_err(|error| {
            crate::Error::generic(format!(
                "sessions.workspace_facts holds malformed JSON: {error}"
            ))
        }),
    }
}

/// Encode a nullable allow-list column: `NULL` means unrestricted.
fn encode_optional_json_list(items: Option<&[String]>) -> crate::Result<Option<String>> {
    items.map(encode_json_list).transpose()
}

/// Decode a list column; a NULL or empty value (a row written before the
/// column existed) is the empty list, and malformed JSON is an error naming the
/// column rather than a silently empty list.
fn decode_json_list<T: serde::de::DeserializeOwned>(
    raw: Option<String>,
    column: &str,
) -> crate::Result<Vec<T>> {
    match raw.as_deref().map(str::trim) {
        None | Some("") => Ok(Vec::new()),
        Some(text) => serde_json::from_str(text).map_err(|error| {
            crate::Error::generic(format!("sessions.{column} holds malformed JSON: {error}"))
        }),
    }
}

/// Decode a nullable allow-list column (`NULL` stays `None`: unrestricted).
fn decode_optional_json_list(
    raw: Option<String>,
    column: &str,
) -> crate::Result<Option<Vec<String>>> {
    match raw {
        None => Ok(None),
        Some(text) => decode_json_list(Some(text), column).map(Some),
    }
}

/// Database model for task launch parameters (legacy).
///
/// This captures the launch parameters used when creating a session.
/// This is separate from the new TaskRecord which is the first-class user entity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskLaunchParamsRecord {
    pub id: i64,
    pub session_id: String,
    pub prompt: String,
    pub repo_url: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub delivery: Option<String>,
    pub instances: Option<i64>,
    pub labels: Option<String>,
    pub browser_automation: i64,
    pub browser_profile: Option<String>,
    pub chatgpt_username: Option<String>,
    pub codex_workspace: Option<String>,
}

/// Database model for events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub id: i64,
    pub session_id: String,
    pub ts: String,
    pub type_: String, // `type` is a keyword in Rust
    pub data: Option<String>,
}

/// Database model for filesystem snapshots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsSnapshotRecord {
    pub id: i64,
    pub session_id: String,
    pub ts: String,
    pub provider: String,
    pub ref_: Option<String>, // `ref` is a keyword in Rust
    pub path: Option<String>,
    pub parent_id: Option<i64>,
    pub metadata: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftRecord {
    pub id: String,
    pub description: String,
    pub repository: String,
    pub branch: Option<String>,
    pub models: String, // JSON string
    pub created_at: String,
    pub updated_at: String,
    /// Repository ID linking to the repository_catalog table.
    /// This enables proper tracking of which cataloged repository a draft belongs to.
    /// If None, the draft was created before multi-repository support or the repository
    /// was removed from the catalog.
    pub repository_id: Option<String>,
}

/// Database operations for repositories.
pub struct RepoStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    tenant: &'a crate::tenant::TenantContext,
    /// Active team sub-scope (Org-Team OT4). See [`TaskStore::with_team`].
    team: Option<crate::tenant::TeamId>,
    /// Whether explicitly organization-level rows may accompany an active
    /// team's rows. Request handlers derive this from authenticated org
    /// authority; local callers retain the historical permissive default.
    include_org_level: bool,
}

impl<'a> RepoStore<'a> {
    /// Create a new RepoStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            database: None,
            tenant,
            team: None,
            include_org_level: true,
        }
    }

    /// Construct a request-scoped repository store from a typed database.
    ///
    /// Hosted PostgreSQL callers must use this constructor so every logical
    /// operation establishes the authenticated, signed organization context on
    /// the same transaction that executes the repository SQL. [`Self::new`]
    /// remains the explicit SQLite/local constructor and refuses PostgreSQL.
    pub fn for_database(
        database: &'a crate::Database,
        tenant: &'a crate::tenant::TenantContext,
    ) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            tenant,
            team: None,
            include_org_level: true,
        }
    }

    /// Refine this store to an active team sub-scope (Org-Team OT4).
    pub fn with_team(mut self, team: Option<crate::tenant::TeamId>) -> Self {
        self.team = team;
        self
    }

    /// Control visibility of explicitly organization-level repository rows.
    ///
    /// An ordinary team member may read only the selected team's rows. Owners,
    /// operators, and explicit local/non-commercial callers may additionally
    /// read `team_id IS NULL` rows. With no selected team, denying org-level
    /// access produces an empty scope rather than widening to the whole org.
    pub fn with_org_level_access(mut self, include_org_level: bool) -> Self {
        self.include_org_level = include_org_level;
        self
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        if let Some(database) = self.database {
            return database.begin_tenant_tx(self.tenant.org_id().as_str()).await;
        }

        let mut tx = self.pool.begin().await?;
        if crate::db_time::conn_is_postgres(tx.as_mut()) {
            return Err(crate::Error::generic(
                "PostgreSQL RepoStore refused: use RepoStore::for_database with an explicit org-context provider",
            ));
        }
        Ok(tx)
    }

    fn team_clause(&self) -> &'static str {
        match (self.team.is_some(), self.include_org_level) {
            (true, true) => " AND (CAST(team_id AS TEXT) = ? OR team_id IS NULL)",
            (true, false) => " AND CAST(team_id AS TEXT) = ?",
            // A typed request with no selected team is an organization-level
            // view, not authority to enumerate every team's rows. Keep the
            // historical whole-org behavior only for the explicit SQLite/local
            // constructor, where there is no commercial team selector.
            (false, true) if self.database.is_none() => "",
            (false, true) => " AND team_id IS NULL",
            (false, false) => " AND 1 = 0",
        }
    }

    fn select_projection(conn: &mut sqlx::AnyConnection) -> &'static str {
        if crate::db_time::conn_is_postgres(conn) {
            r#"CAST(id AS BIGINT), vcs, root_path, remote_url, default_branch,
               to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#
        } else {
            "id, vcs, root_path, remote_url, default_branch, created_at"
        }
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<RepoRecord> {
        Ok(RepoRecord {
            id: row.try_get(0)?,
            vcs: row.try_get(1)?,
            root_path: row.try_get(2)?,
            remote_url: row.try_get(3)?,
            default_branch: row.try_get(4)?,
            created_at: row.try_get(5)?,
        })
    }

    /// Insert a new repository record.
    ///
    /// The repository is automatically assigned to the tenant from the TenantContext.
    pub async fn insert(&self, record: &RepoRecord) -> crate::Result<i64> {
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let id_projection = if is_postgres {
            "CAST(id AS BIGINT)"
        } else {
            "id"
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            INSERT INTO repos (org_id, team_id, vcs, root_path, remote_url, default_branch, created_at)
            VALUES ({org_expression}, ?, ?, ?, ?, ?, {timestamp_expression})
            RETURNING {id_projection}
            "#
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(self.team.as_ref().map(|t| t.as_str()))
            .bind(&record.vcs)
            .bind(&record.root_path)
            .bind(&record.remote_url)
            .bind(&record.default_branch)
            .bind(&record.created_at)
            .fetch_one(tx.as_mut())
            .await?;
        let id: i64 = row.try_get(0)?;
        tx.commit().await?;
        Ok(id)
    }

    /// Get a repository by its root path.
    ///
    /// Only returns the repository if it belongs to the current tenant.
    pub async fn get_by_root_path(&self, root_path: &str) -> crate::Result<Option<RepoRecord>> {
        let mut tx = self.begin_operation().await?;
        let projection = Self::select_projection(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {projection} FROM repos \
                 WHERE root_path = ? AND CAST(org_id AS TEXT) = ?{}",
                self.team_clause()
            ),
        );
        let mut query = sqlx::query(&sql).bind(root_path).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let record = query
            .fetch_optional(tx.as_mut())
            .await?
            .as_ref()
            .map(Self::map_row)
            .transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    /// List all repositories for the current tenant.
    ///
    /// When an active team is set (Org-Team OT4), this narrows to the team's
    /// rows plus org-level (`team_id IS NULL`) rows.
    pub async fn list(&self) -> crate::Result<Vec<RepoRecord>> {
        let mut tx = self.begin_operation().await?;
        let projection = Self::select_projection(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {projection} FROM repos WHERE CAST(org_id AS TEXT) = ?{} \
                 ORDER BY created_at DESC",
                self.team_clause()
            ),
        );
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let rows = query.fetch_all(tx.as_mut()).await?;
        let repos = rows.iter().map(Self::map_row).collect::<crate::Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(repos)
    }

    /// Get a repository by its ID.
    ///
    /// Only returns the repository if it belongs to the current tenant.
    pub async fn get_by_id(&self, id: i64) -> crate::Result<Option<RepoRecord>> {
        let mut tx = self.begin_operation().await?;
        let projection = Self::select_projection(tx.as_mut());
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {projection} FROM repos \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ?{}",
                self.team_clause()
            ),
        );
        let mut query = sqlx::query(&sql).bind(id).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let record = query
            .fetch_optional(tx.as_mut())
            .await?
            .as_ref()
            .map(Self::map_row)
            .transpose()?;
        tx.commit().await?;
        Ok(record)
    }
}

/// Parameters for creating a workspace row.
#[derive(Debug, Clone, Default)]
pub struct CreateWorkspaceParams {
    /// Human-readable workspace name (unique within the owning team).
    pub name: String,
    /// Optional external identifier.
    pub external_id: Option<String>,
}

/// Database operations for workspaces (named logical groupings).
///
/// Workspaces are org-scoped (`org_id`) and, since Org-Team OT1, carry a
/// nullable `team_id` sub-scope. This store threads the OT4 active-team filter
/// onto list + stamps the active team on create, mirroring [`RepoStore`].
pub struct WorkspaceStore<'a> {
    pool: &'a AnyPool,
    tenant: &'a crate::tenant::TenantContext,
    /// Active team sub-scope (Org-Team OT4). See [`TaskStore::with_team`].
    team: Option<crate::tenant::TeamId>,
}

impl<'a> WorkspaceStore<'a> {
    /// Create a new WorkspaceStore with the given pool and tenant context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            tenant,
            team: None,
        }
    }

    /// Refine this store to an active team sub-scope (Org-Team OT4).
    pub fn with_team(mut self, team: Option<crate::tenant::TeamId>) -> Self {
        self.team = team;
        self
    }

    /// Insert a new workspace, stamping the active team (OT4) when one is set.
    pub async fn insert(&self, params: &CreateWorkspaceParams) -> crate::Result<i64> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO workspaces (org_id, team_id, name, external_id, created_at)
            VALUES (?, ?, ?, ?, ?) RETURNING id
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(self.team.as_ref().map(|t| t.as_str()))
            .bind(&params.name)
            .bind(&params.external_id)
            .bind(&now)
            .fetch_one(self.pool)
            .await?;
        let id: i64 = row.try_get(0)?;
        Ok(id)
    }

    /// List workspaces for the current tenant.
    ///
    /// When an active team is set (Org-Team OT4), this narrows to the team's
    /// rows plus org-level (`team_id IS NULL`) rows.
    pub async fn list(&self) -> crate::Result<Vec<WorkspaceRecord>> {
        let mut sql = String::from(
            "SELECT id, name, external_id, created_at \
             FROM workspaces WHERE CAST(org_id AS TEXT) = ?",
        );
        if self.team.is_some() {
            sql.push_str(" AND (team_id = ? OR team_id IS NULL)");
        }
        sql.push_str(" ORDER BY created_at DESC");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str().to_string());
        }
        let rows = query.fetch_all(self.pool).await?;
        let mut result = Vec::new();
        for row in rows {
            result.push(WorkspaceRecord {
                id: row.try_get(0)?,
                name: row.try_get(1)?,
                external_id: row.try_get(2)?,
                created_at: row.try_get(3)?,
            });
        }
        Ok(result)
    }
}

/// Database operations for agents.
pub struct AgentStore<'a> {
    pool: &'a AnyPool,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> AgentStore<'a> {
    /// Create a new AgentStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { pool, tenant }
    }

    /// Insert a new agent record.
    ///
    /// The agent is automatically assigned to the tenant from the TenantContext.
    pub async fn insert(&self, record: &AgentRecord) -> crate::Result<i64> {
        let row = sqlx::query(
            r#"
            INSERT INTO agents (org_id, name, version, metadata)
            VALUES (?, ?, ?, ?) RETURNING id
            "#,
        )
        .bind(self.tenant.org_id().as_str())
        .bind(&record.name)
        .bind(&record.version)
        .bind(&record.metadata)
        .fetch_one(self.pool)
        .await?;
        let id: i64 = row.try_get(0)?;
        Ok(id)
    }

    /// Get an agent by its name and version.
    ///
    /// Only returns the agent if it belongs to the current tenant.
    pub async fn get_by_name_version(
        &self,
        name: &str,
        version: &str,
    ) -> crate::Result<Option<AgentRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, name, version, metadata
            FROM agents WHERE name = ? AND version = ? AND org_id = ?
            "#,
        )
        .bind(name)
        .bind(version)
        .bind(self.tenant.org_id().as_str())
        .fetch_optional(self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(AgentRecord {
                id: row.try_get(0)?,
                name: row.try_get(1)?,
                version: row.try_get(2)?,
                metadata: row.try_get(3)?,
            })),
            None => Ok(None),
        }
    }
}

/// Database operations for runtimes.
pub struct RuntimeStore<'a> {
    pool: &'a AnyPool,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> RuntimeStore<'a> {
    /// Create a new RuntimeStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { pool, tenant }
    }

    /// Insert a new runtime record.
    ///
    /// The runtime is automatically assigned to the tenant from the TenantContext.
    pub async fn insert(&self, record: &RuntimeRecord) -> crate::Result<i64> {
        let row = sqlx::query(
            r#"
            INSERT INTO runtimes (org_id, type, devcontainer_path, metadata)
            VALUES (?, ?, ?, ?) RETURNING id
            "#,
        )
        .bind(self.tenant.org_id().as_str())
        .bind(&record.type_)
        .bind(&record.devcontainer_path)
        .bind(&record.metadata)
        .fetch_one(self.pool)
        .await?;
        let id: i64 = row.try_get(0)?;
        Ok(id)
    }

    /// Get or insert the 'local' runtime for the current tenant.
    ///
    /// Only accesses runtimes belonging to the current tenant.
    pub async fn get_or_insert_local(&self) -> crate::Result<i64> {
        // Try to find existing local runtime for this tenant
        let row = sqlx::query(
            r#"
            SELECT id FROM runtimes WHERE type = 'local' AND org_id = ?
            "#,
        )
        .bind(self.tenant.org_id().as_str())
        .fetch_optional(self.pool)
        .await?;

        if let Some(row) = row {
            return Ok(row.try_get(0)?);
        }

        // Insert new local runtime for this tenant
        let row = sqlx::query(
            r#"
            INSERT INTO runtimes (org_id, type, devcontainer_path, metadata)
            VALUES (?, 'local', NULL, NULL) RETURNING id
            "#,
        )
        .bind(self.tenant.org_id().as_str())
        .fetch_one(self.pool)
        .await?;
        let id: i64 = row.try_get(0)?;
        Ok(id)
    }
}

/// The ids of the sessions this server deleted and recorded
/// ([`SessionStore::delete_and_record`]): what a single-user server loads when
/// it starts, so a deleted session stays deleted across restarts.
pub async fn recorded_session_deletions(
    pool: &sqlx::AnyPool,
) -> crate::Result<std::collections::HashSet<String>> {
    let rows = sqlx::query("SELECT session_id FROM session_deletions").fetch_all(pool).await?;
    rows.iter()
        .map(|row| Ok(sqlx::Row::try_get::<String, _>(row, "session_id")?))
        .collect()
}

/// Database operations for sessions.
///
/// All operations are automatically scoped to the tenant specified in TenantContext.
pub struct SessionStore {
    pool: AnyPool,
    database: Option<crate::Database>,
    tenant: crate::tenant::TenantContext,
    /// Active team sub-scope (Org-Team OT4). See [`TaskStore::with_team`].
    team: Option<crate::tenant::TeamId>,
    /// The hub replica that owns the sessions this store inserts
    /// ([`Self::with_owner_node`]); `None` on a single-node server, which owns
    /// every session and records no owner.
    owner_node: Option<String>,
}

#[async_trait::async_trait]
impl crate::session_git_state::Store for SessionStore {
    async fn inspection_load(&self, session_id: &str) -> anyhow::Result<Option<String>> {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut tx = self.begin_operation().await?;
            let sql = portable_conn(
                tx.as_mut(),
                "SELECT git_inspection FROM sessions WHERE id = ? AND CAST(org_id AS TEXT) = ?",
            );
            let row = sqlx::query(&sql)
                .bind(session_id)
                .bind(self.tenant.org_id().as_str())
                .fetch_optional(tx.as_mut())
                .await?;
            let value = row.map(|row| row.try_get::<Option<String>, _>(0)).transpose()?.flatten();
            tx.commit().await?;
            Ok(value)
        })
        .await?
    }
    async fn inspection_cas(
        &self,
        session_id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut tx = self.begin_operation().await?;
            let sql = portable_conn(tx.as_mut(), "UPDATE sessions SET git_inspection = ? WHERE id = ? AND CAST(org_id AS TEXT) = ? AND (git_inspection = ? OR (git_inspection IS NULL AND CAST(? AS TEXT) IS NULL))");
            let result = sqlx::query(&sql).bind(value).bind(session_id).bind(self.tenant.org_id().as_str()).bind(expected).bind(expected).execute(tx.as_mut()).await?;
            tx.commit().await?;
            Ok(result.rows_affected() == 1)
        }).await?
    }
}

/// A session row written inside an open transaction, waiting for its launch
/// parameters (see [`SessionStore::insert_pending`]). Committing is the only
/// way to publish the row; dropping it rolls the row back.
pub struct PendingSessionInsert<'a> {
    org_id: String,
    session_id: String,
    tx: sqlx::Transaction<'a, Any>,
}

impl PendingSessionInsert<'_> {
    /// Write `launch_params` in the session row's transaction and commit both,
    /// returning the launch-parameters row id.
    pub async fn commit_with_launch_params(
        mut self,
        launch_params: &TaskLaunchParamsRecord,
    ) -> crate::Result<i64> {
        if launch_params.session_id != self.session_id {
            return Err(crate::Error::generic(format!(
                "launch parameters for session {} cannot be recorded with session {}",
                launch_params.session_id, self.session_id
            )));
        }
        let id = insert_launch_params_on(self.tx.as_mut(), &self.org_id, launch_params).await?;
        self.tx.commit().await?;
        Ok(id)
    }
}

/// Database-native filters for the bounded session-list monitoring path.
///
/// The REST contract owns pagination, while this type keeps the persistence
/// crate independent from HTTP types and lets SQLite/PostgreSQL apply the
/// filters before decoding session records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionListFilter {
    pub status: Option<String>,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    /// Only the sessions shown with this handle: those whose latest binding
    /// (`session_handles`, current or released, as the list shows it) has
    /// this name, in the scope instance `qualifier` names when it is given.
    pub handle: Option<SessionHandleFilter>,
    /// Only the sessions whose shown handle's name ends in `@<manager>`.
    /// The value is a name without `@` (the REST handler validates it).
    pub manager: Option<String>,
    /// Only the sessions naming this id among their `parent_session_ids`.
    pub parent_session_id: Option<String>,
    /// Only the rows after this one in the listing's order (newest first):
    /// a keyset page. It narrows the rows read, never the count, and always
    /// within the organization and team scope.
    pub after: Option<SessionListKey>,
}

/// A row's place in the listing's order, `started_at` then `id`, both
/// descending, as the rows are stored: the `started_at` text and the id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionListKey {
    pub started_at: String,
    pub id: String,
}

/// The handle a session list is narrowed to ([`SessionListFilter::handle`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHandleFilter {
    /// The scope instance (a full handle's `<qualifier>`); `None` matches the
    /// name in every scope.
    pub qualifier: Option<String>,
    pub name: String,
}

/// `text` as a literal inside a `LIKE … ESCAPE '!'` pattern.
fn like_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '!') {
            out.push('!');
        }
        out.push(c);
    }
    out
}

/// The `parent_session_ids` text that names `parent` as an element: the
/// column is a JSON array of strings ([`crate::SpawnParentage::encode`]), so
/// the id's own JSON string, quotes included, occurs in it exactly when the
/// array holds that id.
fn parent_element_needle(parent: &str) -> String {
    serde_json::to_string(parent).unwrap_or_else(|_| format!("\"{parent}\""))
}

/// The statuses a session list's status filter names, lower-cased: one, or
/// several separated by commas. At least one entry, so the `IN` list
/// [`push_session_list_filters`] writes is never empty.
fn session_status_filter_entries(status: &str) -> Vec<String> {
    let entries: Vec<String> = status
        .split(',')
        .map(|entry| entry.trim().to_ascii_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect();
    if entries.is_empty() {
        vec![String::new()]
    } else {
        entries
    }
}

/// The values [`push_session_list_filters`] binds, in the order it appends
/// their placeholders (`postgres` as given to it).
fn session_list_filter_binds(
    filter: &SessionListFilter,
    org_id: &str,
    postgres: bool,
) -> Vec<String> {
    let mut binds = Vec::new();
    if let Some(status) = filter.status.as_ref() {
        binds.extend(session_status_filter_entries(status));
    }
    if let Some(project_id) = filter.project_id.as_ref() {
        binds.push(project_id.clone());
    }
    if let Some(task_id) = filter.task_id.as_ref() {
        binds.push(task_id.clone());
    }
    if let Some(handle) = filter.handle.as_ref().filter(|_| !postgres) {
        binds.push(org_id.to_string());
        binds.push(handle.name.clone());
        if let Some(qualifier) = handle.qualifier.as_ref() {
            binds.push(qualifier.clone());
        }
    }
    if let Some(manager) = filter.manager.as_ref().filter(|_| !postgres) {
        binds.push(org_id.to_string());
        binds.push(format!("%@{}", like_literal(manager)));
    }
    if let Some(parent) = filter.parent_session_id.as_ref() {
        binds.push(parent_element_needle(parent));
    }
    binds
}

/// A newest-first prefix of matching session rows and the full filtered count.
#[derive(Debug, Clone)]
pub struct SessionListPage {
    pub records: Vec<SessionRecord>,
    pub total: usize,
}

/// The sessions whose shown handle is a binding row matching the condition
/// appended after it: the session's latest binding, current or released,
/// which is the one the list shows (`ah_rest_server::session_handles`
/// reads the same row). The latest bindings are one uncorrelated
/// `GROUP BY`, computed once per statement, rather than a `MAX` per row.
const SHOWN_HANDLE_SUBQUERY_HEAD: &str = " AND id IN (SELECT h.session_id FROM session_handles h \
     WHERE CAST(h.org_id AS TEXT) = ? \
       AND h.id IN (SELECT MAX(h2.id) FROM session_handles h2 GROUP BY h2.session_id) \
       AND ";

/// Append `filter`'s conditions; [`session_list_filter_binds`] gives their
/// values in the same order. `postgres` selects the substring function.
fn push_session_list_filters(sql: &mut String, filter: &SessionListFilter, postgres: bool) {
    if let Some(status) = filter.status.as_ref() {
        // One status, or several separated by commas (the REST list's
        // `status=running,queued`): `IN` over each, bound in that order by
        // [`session_list_filter_binds`].
        let placeholders = vec!["?"; session_status_filter_entries(status).len()].join(", ");
        sql.push_str(&format!(" AND status IN ({placeholders})"));
    }
    if filter.project_id.is_some() {
        sql.push_str(" AND project_id = ?");
    }
    if filter.task_id.is_some() {
        sql.push_str(" AND task_id = ?");
    }
    // A PostgreSQL store claims no handles yet (Session-Handles.md
    // § Implementation status, milestone M7) and its serving roles hold no
    // grant on `session_handles`, so a handle or manager filter matches
    // nothing there, without reading the table.
    if postgres && (filter.handle.is_some() || filter.manager.is_some()) {
        sql.push_str(" AND 1 = 0");
    } else if let Some(handle) = filter.handle.as_ref() {
        sql.push_str(SHOWN_HANDLE_SUBQUERY_HEAD);
        sql.push_str("h.name = ?");
        if handle.qualifier.is_some() {
            sql.push_str(" AND h.qualifier = ?");
        }
        sql.push(')');
    }
    if filter.manager.is_some() && !postgres {
        // Names hold at most one `@` (Session-Handles.md SH-AREQ2) and are
        // lowercase, as the validated manager is, so a suffix match is the
        // manager part exactly, whatever the dialect's `LIKE` case rule.
        sql.push_str(SHOWN_HANDLE_SUBQUERY_HEAD);
        sql.push_str("h.name LIKE ? ESCAPE '!')");
    }
    if filter.parent_session_id.is_some() {
        // A case-sensitive substring test: SQLite's `LIKE` folds ASCII case,
        // and an id is matched exactly.
        if postgres {
            sql.push_str(" AND strpos(COALESCE(parent_session_ids, ''), ?) > 0");
        } else {
            sql.push_str(" AND instr(COALESCE(parent_session_ids, ''), ?) > 0");
        }
    }
}

/// The `sessions` columns a listing decodes (`SessionStore::map_row`).
const SESSION_LIST_COLUMNS: &str = "id, task_id, role, project_id, repo_id, workspace_id, \
    agent_id, runtime_id, multiplexer_kind, mux_session, mux_window, pane_left, pane_right, \
    pid_agent, status, log_path, workspace_path, started_at, ended_at, agent_config, \
    runtime_config, parent_session_ids, continues_from, forked_from_session_id, \
    forked_from_moment_id, forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, \
    head_snapshot_id, starting_point_selection_kind, starting_point_artifact_identity, \
    starting_point_fallback_reason, associated_account, associated_provider, account_lineage, \
    effective_allowed_providers, effective_allowed_accounts, history_exposed_repositories, \
    priority, origin_front_end, governing_data_sources, workspace_facts";

/// The statement counting the rows of a listing (its `total`).
pub(crate) fn session_list_count_sql(
    team: Option<&crate::tenant::TeamId>,
    filter: &SessionListFilter,
    postgres: bool,
) -> String {
    let mut sql = "SELECT COUNT(*) FROM sessions WHERE ".to_string();
    push_session_list_scope(&mut sql, team, postgres);
    push_session_list_filters(&mut sql, filter, postgres);
    sql
}

/// The statement reading a listing's rows, newest first, with a `LIMIT`
/// when `limited`. Binds: the scope's, the filters', the key's (`started_at`
/// twice, then `id`), then the limit.
pub(crate) fn session_list_rows_sql(
    team: Option<&crate::tenant::TeamId>,
    filter: &SessionListFilter,
    postgres: bool,
    limited: bool,
) -> String {
    let mut sql = format!("SELECT {SESSION_LIST_COLUMNS} FROM sessions WHERE ");
    push_session_list_scope(&mut sql, team, postgres);
    push_session_list_filters(&mut sql, filter, postgres);
    if filter.after.is_some() {
        // Strictly after the key in `started_at DESC, id DESC`. The first
        // conjunct bounds the index range on both databases; written as one
        // disjunction, PostgreSQL filters the range from the newest row
        // instead (issues/2026-11-26-on-postgresql-the-session-list-scope-
        // casts-org-id-to-text-and-scans-every-organization.org).
        sql.push_str(" AND started_at <= ? AND (started_at < ? OR id < ?)");
    }
    sql.push_str(" ORDER BY started_at DESC, id DESC");
    if limited {
        sql.push_str(" LIMIT ?");
    }
    sql
}

/// The listing's organization and team scope. On SQLite `org_id` is compared
/// as stored, so the scope is a search of `idx_sessions_tenant_started`
/// rather than a scan of every row in every organization, followed by a sort
/// (Hub Hot-Path Performance L4); PostgreSQL's `org_id` is a `uuid` compared
/// as text.
/// The tenant (and team) scope of a session listing, the first condition of
/// its `WHERE`, binding the organization id, then the team id when there is
/// one.
///
/// Written so the database uses the tenant indexes (`idx_sessions_tenant*`,
/// `idx_sessions_team`; HHP-M2 L3, `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`):
/// a function of the column (`CAST(org_id AS TEXT) = ?`) is served by no
/// index, so the table was scanned for every listing. On SQLite `org_id` and
/// `team_id` are `TEXT` and compare as they are. On PostgreSQL `org_id` is a
/// `uuid`, so the bound id is cast instead of the column (a whole-table scan
/// there measured 36 ms against 0.06 ms for the index); `team_id` is `text`
/// on both.
fn push_session_list_scope(sql: &mut String, team: Option<&crate::tenant::TeamId>, postgres: bool) {
    sql.push_str(if postgres {
        "org_id = CAST(? AS uuid)"
    } else {
        "org_id = ?"
    });
    if team.is_some() {
        sql.push_str(" AND (team_id = ? OR team_id IS NULL)");
    }
}

impl SessionStore {
    /// Create a new SessionStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &AnyPool, tenant: &crate::tenant::TenantContext) -> Self {
        Self {
            pool: pool.clone(),
            database: None,
            tenant: tenant.clone(),
            team: None,
            owner_node: None,
        }
    }

    /// Construct a request-scoped session store backed by the typed database
    /// org-context authority.
    pub fn for_database(database: &crate::Database, tenant: &crate::tenant::TenantContext) -> Self {
        Self {
            pool: database.pool().clone(),
            database: Some(database.clone()),
            tenant: tenant.clone(),
            team: None,
            owner_node: None,
        }
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'_, Any>> {
        if let Some(database) = self.database.as_ref() {
            database.begin_tenant_tx(self.tenant.org_id().as_str()).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    /// Whether this store's database keeps the hub's executor route rows
    /// (`executor_session_routes`), so that a session's end deletes its row.
    ///
    /// Every store keeps them except one built [`Self::for_database`] on a
    /// PostgreSQL database that is not a single-owner hub's
    /// ([`crate::Database::is_single_owner_postgres`]): a hosted database,
    /// where multi-replica mode never runs and the request login holds no
    /// privilege on the route rows (SEC-890). A store built [`Self::new`] on a
    /// bare pool keeps them: the single-owner hub's replicas build their
    /// stores that way on its PostgreSQL pool.
    pub fn keeps_hub_routes(&self) -> bool {
        match self.database.as_ref() {
            Some(database) => {
                database.backend() != crate::DatabaseBackend::Postgres
                    || database.is_single_owner_postgres()
            }
            None => true,
        }
    }

    /// Refine this store to an active team sub-scope (Org-Team OT4).
    pub fn with_team(mut self, team: Option<crate::tenant::TeamId>) -> Self {
        self.team = team;
        self
    }

    /// Record `owner_node` as the owning hub replica of every session this
    /// store inserts, in the insert's own transaction
    /// ([`crate::SessionOwnerStore`]; FHA-M8 G1). `None`, the default, records
    /// no owner: a single-node server owns every session.
    pub fn with_owner_node(mut self, owner_node: Option<String>) -> Self {
        self.owner_node = owner_node;
        self
    }

    /// Validate the columns required by the production session-list path.
    ///
    /// `LIMIT 0` forces the database to prepare and validate both statements
    /// without scanning historical rows. This is suitable for daemon readiness:
    /// it detects a stale or partially migrated schema without invoking the
    /// comparatively expensive listing and reconciliation machinery.
    pub async fn validate_list_schema(pool: &AnyPool) -> crate::Result<()> {
        sqlx::query(
            r#"
            SELECT id, org_id, team_id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                   forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                   starting_point_selection_kind, starting_point_artifact_identity,
                   starting_point_fallback_reason,
                   associated_account, associated_provider, account_lineage,
                   effective_allowed_providers, effective_allowed_accounts,
                   history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                   workspace_facts
            FROM sessions
            LIMIT 0
            "#,
        )
        .fetch_all(pool)
        .await?;
        sqlx::query(
            r#"
            SELECT id, org_id, session_id, prompt, repo_url, branch, "commit", delivery, instances,
                   labels, browser_automation, browser_profile, chatgpt_username, codex_workspace
            FROM task_launch_params
            LIMIT 0
            "#,
        )
        .fetch_all(pool)
        .await?;
        Ok(())
    }

    /// Return the newest persisted prefix after org- and team-scoped SQL filtering.
    ///
    /// The count and row queries are deliberately separate: callers need the
    /// full total for HTTP pagination, but only the requested prefix is decoded
    /// and joined to task launch parameters.
    pub async fn list_filtered_prefix(
        &self,
        filter: &SessionListFilter,
        limit: Option<usize>,
    ) -> crate::Result<SessionListPage> {
        let mut tx = self.begin_operation().await?;
        // `sqlx::QueryBuilder<Any>` always emits SQLite-style `?` binds and the
        // Any driver forwards them verbatim to PostgreSQL. Build the dynamic SQL
        // first, pass it through the repository's dialect adapter, and then bind
        // in the same condition order used to append clauses.
        let postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let filter_binds =
            session_list_filter_binds(filter, self.tenant.org_id().as_str(), postgres);
        let count_sql = session_list_count_sql(self.team.as_ref(), filter, postgres);
        let count_sql = portable_conn(tx.as_mut(), &count_sql);
        let mut count_query =
            sqlx::query_scalar::<Any, i64>(&count_sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            count_query = count_query.bind(team.as_str());
        }
        for value in &filter_binds {
            count_query = count_query.bind(value.as_str());
        }
        let total_i64 = count_query.fetch_one(tx.as_mut()).await?;
        let total = usize::try_from(total_i64).map_err(|_| {
            crate::Error::Generic(format!("invalid negative session count: {total_i64}"))
        })?;

        let sql_limit = limit
            .map(|limit| {
                i64::try_from(limit).map_err(|_| {
                    crate::Error::Generic(format!("session list limit is too large: {limit}"))
                })
            })
            .transpose()?;
        let rows_sql =
            session_list_rows_sql(self.team.as_ref(), filter, postgres, sql_limit.is_some());

        let rows_sql = portable_conn(tx.as_mut(), &rows_sql);
        let mut rows_query = sqlx::query(&rows_sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            rows_query = rows_query.bind(team.as_str());
        }
        for value in &filter_binds {
            rows_query = rows_query.bind(value.as_str());
        }
        if let Some(after) = filter.after.as_ref() {
            rows_query = rows_query
                .bind(after.started_at.as_str())
                .bind(after.started_at.as_str())
                .bind(after.id.as_str());
        }
        if let Some(limit) = sql_limit {
            rows_query = rows_query.bind(limit);
        }

        let rows = rows_query.fetch_all(tx.as_mut()).await?;
        let records = rows.iter().map(Self::map_row).collect::<crate::Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(SessionListPage { records, total })
    }

    /// Return which candidate IDs already have authoritative persisted rows.
    ///
    /// The bounded REST path uses this to avoid replaying legacy AHR files for
    /// sessions that SQLite already represents, and to distinguish cache-only
    /// create-race entries from stale cached copies of persisted sessions.
    pub async fn existing_ids(&self, session_ids: &[String]) -> crate::Result<HashSet<String>> {
        const CHUNK_SIZE: usize = 500;

        let mut tx = self.begin_operation().await?;
        let mut existing = HashSet::new();
        let postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        for chunk in session_ids.chunks(CHUNK_SIZE) {
            if chunk.is_empty() {
                continue;
            }
            let mut sql = "SELECT id FROM sessions WHERE ".to_string();
            push_session_list_scope(&mut sql, self.team.as_ref(), postgres);
            sql.push_str(" AND id IN (");
            for index in 0..chunk.len() {
                if index > 0 {
                    sql.push_str(", ");
                }
                sql.push('?');
            }
            sql.push(')');
            let sql = portable_conn(tx.as_mut(), &sql);

            let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
            if let Some(team) = self.team.as_ref() {
                query = query.bind(team.as_str());
            }
            for session_id in chunk {
                query = query.bind(session_id);
            }

            for row in query.fetch_all(tx.as_mut()).await? {
                existing.insert(row.try_get("id")?);
            }
        }
        tx.commit().await?;
        Ok(existing)
    }

    /// The rows of `session_ids` in this store's organization and team scope
    /// (the listing's scope: the team's rows and the organization-level
    /// ones), in no particular order; an id without such a row is left out.
    /// A reader that already knows which sessions it wants (the inbox's
    /// waiting sessions) reads only those instead of the whole listing.
    pub async fn list_by_ids(&self, session_ids: &[String]) -> crate::Result<Vec<SessionRecord>> {
        const CHUNK_SIZE: usize = 500;

        let mut tx = self.begin_operation().await?;
        let mut records = Vec::with_capacity(session_ids.len());
        let postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        for chunk in session_ids.chunks(CHUNK_SIZE) {
            if chunk.is_empty() {
                continue;
            }
            let mut sql = format!("SELECT {SESSION_LIST_COLUMNS} FROM sessions WHERE ");
            push_session_list_scope(&mut sql, self.team.as_ref(), postgres);
            sql.push_str(" AND id IN (");
            sql.push_str(&vec!["?"; chunk.len()].join(", "));
            sql.push(')');
            let sql = portable_conn(tx.as_mut(), &sql);

            let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
            if let Some(team) = self.team.as_ref() {
                query = query.bind(team.as_str());
            }
            for session_id in chunk {
                query = query.bind(session_id);
            }
            for row in query.fetch_all(tx.as_mut()).await? {
                records.push(Self::map_row(&row)?);
            }
        }
        tx.commit().await?;
        Ok(records)
    }

    /// Return the authoritative nullable owning-team scope for a session in
    /// this authenticated organization. The outer option distinguishes a
    /// missing/foreign row from an explicitly org-level row.
    pub async fn team_scope(&self, session_id: &str) -> crate::Result<Option<Option<String>>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT CAST(team_id AS TEXT) FROM sessions \
             WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let scope = sqlx::query_scalar::<_, Option<String>>(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(scope)
    }

    /// [`Self::team_scope`] of each of `session_ids`, in one statement per
    /// 500 ids: the owning team of each session with a row in this
    /// organization (`None`: org-level); an id without a row is left out.
    /// For a reader of many sessions at once (the roster's seed after a
    /// restart), which would otherwise read them one at a time.
    pub async fn team_scopes(
        &self,
        session_ids: &[String],
    ) -> crate::Result<HashMap<String, Option<String>>> {
        const CHUNK_SIZE: usize = 500;

        let mut tx = self.begin_operation().await?;
        let mut scopes = HashMap::with_capacity(session_ids.len());
        let postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        for chunk in session_ids.chunks(CHUNK_SIZE) {
            let mut sql =
                "SELECT id, CAST(team_id AS TEXT) AS team_id FROM sessions WHERE ".to_string();
            push_session_list_scope(&mut sql, None, postgres);
            sql.push_str(" AND id IN (");
            sql.push_str(&vec!["?"; chunk.len()].join(", "));
            sql.push(')');
            let sql = portable_conn(tx.as_mut(), &sql);
            let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
            for session_id in chunk {
                query = query.bind(session_id);
            }
            for row in query.fetch_all(tx.as_mut()).await? {
                scopes.insert(row.try_get("id")?, row.try_get("team_id")?);
            }
        }
        tx.commit().await?;
        Ok(scopes)
    }

    /// Look up the tenant that owns a session ID without returning session data.
    ///
    /// This is intended for already-authorized lifecycle cleanup paths that need
    /// to evict or delete an opaque session handle after the tenant-scoped
    /// authorization check has happened at the API boundary.
    pub async fn tenant_id_for_session(
        pool: &AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable(
            pool,
            r#"
            SELECT CAST(org_id AS TEXT) FROM sessions WHERE id = ?
            "#,
        )
        .await?;
        let org_id = sqlx::query_scalar::<_, String>(&sql)
            .bind(session_id)
            .fetch_optional(pool)
            .await?;
        Ok(org_id)
    }

    /// The OWNING TEAM of a session (its OT1 `team_id` sub-scope), or `None` when
    /// the session is org-level (`team_id IS NULL`) or does not exist.
    ///
    /// This is the "resource's owning team" the team-membership AND-gate reads to
    /// decide whether team membership is required for access
    /// (`crates/ah-rest-server/src/grantee_resolver.rs`, Org-Team OT3). A NULL
    /// `team_id` means org-level — no team restriction applies. UUID-safe cast so
    /// the value decodes as text on both backends.
    pub async fn team_id_for_session(
        pool: &AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable(
            pool,
            r#"
            SELECT CAST(team_id AS TEXT) FROM sessions
             WHERE id = ? AND team_id IS NOT NULL
            "#,
        )
        .await?;
        let team_id = sqlx::query_scalar::<_, String>(&sql)
            .bind(session_id)
            .fetch_optional(pool)
            .await?;
        Ok(team_id)
    }

    /// Insert a new session record.
    ///
    /// The session is automatically assigned to the tenant from the TenantContext.
    pub async fn insert(&self, record: &SessionRecord) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        self.insert_on(tx.as_mut(), record).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Insert a new session record together with its launch parameters, in
    /// ONE transaction.
    ///
    /// A `queued` session is visible to every executor polling the shared
    /// database the moment its row commits, and its labels — what decides how
    /// it is launched (an operation's execution session runs its pinned
    /// program, never an agent) — live in its launch parameters. Committed
    /// separately, an executor could claim the session between the two and
    /// launch it without its labels.
    pub async fn insert_with_launch_params(
        &self,
        record: &SessionRecord,
        launch_params: &TaskLaunchParamsRecord,
    ) -> crate::Result<i64> {
        if launch_params.session_id != record.id {
            return Err(crate::Error::generic(format!(
                "launch parameters for session {} cannot be recorded with session {}",
                launch_params.session_id, record.id
            )));
        }
        self.insert_pending(record)
            .await?
            .commit_with_launch_params(launch_params)
            .await
    }

    /// The first half of [`Self::insert_with_launch_params`]: write the
    /// session row inside a transaction that is NOT committed yet, so nothing
    /// outside it can see the row until [`PendingSessionInsert::commit_with_launch_params`]
    /// writes the launch parameters in the same transaction and commits both.
    ///
    /// Split only so a caller can observe the moment between the two writes
    /// (the REST server's test-support insert probe, which proves that no
    /// other replica can see the session there). Dropping the pending insert
    /// rolls the row back.
    pub async fn insert_pending(
        &self,
        record: &SessionRecord,
    ) -> crate::Result<PendingSessionInsert<'_>> {
        let mut tx = self.begin_operation().await?;
        self.insert_on(tx.as_mut(), record).await?;
        Ok(PendingSessionInsert {
            org_id: self.tenant.org_id().as_str().to_string(),
            session_id: record.id.clone(),
            tx,
        })
    }

    /// [`Self::insert`] on a caller-owned connection, normally the session
    /// org's signed transaction ([`crate::Database::begin_tenant_tx`]), so the
    /// row commits or rolls back together with the caller's other writes.
    ///
    /// A hosted session is placed this way: its row, its launch parameters and
    /// its executor assignment are one transaction, so no replica ever sees a
    /// `queued` session without the placement that says where it runs.
    pub async fn insert_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        record: &SessionRecord,
    ) -> crate::Result<()> {
        // The exposure record never shrinks (`specs/Credentials-Management.md`,
        // "History exposure, in general"): an upsert that carries a binding
        // replaces the affinity columns (see the CASEs below), so what it
        // writes is its affinity merged into the row's, read under the row's
        // write lock (taken first: a transaction that will write must write
        // first, `specs/State-Persistence.md`, "Concurrency and Locking").
        // A row that does not exist yet is written as given.
        self.lock_session_row(&mut *conn, &record.id).await?;
        let affinity = self
            .affinity_merged_with_row_on(&mut *conn, &record.id, &record.account_affinity())
            .await?;
        // The task handler and its polymorphic SessionStore can persist the same
        // session in either order. Use a portable, tenant-fenced UPSERT: unlike
        // SQLite's INSERT OR REPLACE it works on Postgres and does not delete the
        // existing row (which could trigger cascades).
        let tenant_id_expression = if crate::db_time::conn_is_postgres(&mut *conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let template = format!(
            r#"
            INSERT INTO sessions (
                id, org_id, team_id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                starting_point_selection_kind, starting_point_artifact_identity,
                starting_point_fallback_reason,
                associated_account, associated_provider, account_lineage,
                effective_allowed_providers, effective_allowed_accounts,
                history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                workspace_facts
            )
            VALUES (?, {tenant_id_expression}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                org_id = excluded.org_id,
                team_id = excluded.team_id,
                task_id = excluded.task_id,
                role = excluded.role,
                project_id = excluded.project_id,
                repo_id = excluded.repo_id,
                workspace_id = excluded.workspace_id,
                agent_id = excluded.agent_id,
                runtime_id = excluded.runtime_id,
                multiplexer_kind = excluded.multiplexer_kind,
                mux_session = excluded.mux_session,
                mux_window = excluded.mux_window,
                pane_left = excluded.pane_left,
                pane_right = excluded.pane_right,
                pid_agent = excluded.pid_agent,
                status = excluded.status,
                log_path = excluded.log_path,
                workspace_path = excluded.workspace_path,
                started_at = excluded.started_at,
                ended_at = excluded.ended_at,
                agent_config = excluded.agent_config,
                -- What the launch recorded (its sandbox, its tool list): an
                -- upsert that carries none keeps the row's.
                runtime_config = COALESCE(excluded.runtime_config, sessions.runtime_config),
                parent_session_ids = excluded.parent_session_ids,
                continues_from = excluded.continues_from,
                forked_from_session_id = excluded.forked_from_session_id,
                forked_from_moment_id = excluded.forked_from_moment_id,
                forked_from_snapshot_id = excluded.forked_from_snapshot_id,
                agentharborfs_branch_id = excluded.agentharborfs_branch_id,
                base_snapshot_id = excluded.base_snapshot_id,
                head_snapshot_id = excluded.head_snapshot_id,
                starting_point_selection_kind = excluded.starting_point_selection_kind,
                starting_point_artifact_identity = excluded.starting_point_artifact_identity,
                starting_point_fallback_reason = excluded.starting_point_fallback_reason,
                -- An upsert that does not know the session's account (a
                -- projection written by a component that never selected one)
                -- must not erase a binding recorded by the launch that did:
                -- the affinity columns are only ever replaced by a row that
                -- carries a binding of its own, and then by its affinity
                -- merged into the row's (bound above), so the exposure record
                -- never shrinks and the allow-lists never widen. SDS7: and never once the
                -- session has a data-source governing set; from then on only
                -- record_account_affinity and record_account_switch, which
                -- check the binding against that set under the row lock, may
                -- change them, so an upsert cannot rebind the session to an
                -- account a source it read excludes.
                associated_account = CASE WHEN excluded.associated_account IS NULL
                    OR sessions.governing_data_sources <> '[]'
                    THEN sessions.associated_account ELSE excluded.associated_account END,
                associated_provider = CASE WHEN excluded.associated_account IS NULL
                    OR sessions.governing_data_sources <> '[]'
                    THEN sessions.associated_provider ELSE excluded.associated_provider END,
                account_lineage = CASE WHEN excluded.associated_account IS NULL
                    OR sessions.governing_data_sources <> '[]'
                    THEN sessions.account_lineage ELSE excluded.account_lineage END,
                effective_allowed_providers = CASE WHEN excluded.associated_account IS NULL
                    OR sessions.governing_data_sources <> '[]'
                    THEN sessions.effective_allowed_providers ELSE excluded.effective_allowed_providers END,
                effective_allowed_accounts = CASE WHEN excluded.associated_account IS NULL
                    OR sessions.governing_data_sources <> '[]'
                    THEN sessions.effective_allowed_accounts ELSE excluded.effective_allowed_accounts END,
                history_exposed_repositories = CASE WHEN excluded.associated_account IS NULL
                    OR sessions.governing_data_sources <> '[]'
                    THEN sessions.history_exposed_repositories ELSE excluded.history_exposed_repositories END,
                priority = excluded.priority,
                -- Set once, when the session is created (FES-AREQ10): a later
                -- upsert, which may not know it, never changes a recorded
                -- origin, and fills one in only for a row that had none.
                origin_front_end = CASE WHEN sessions.origin_front_end = 'unknown'
                    THEN excluded.origin_front_end ELSE sessions.origin_front_end END,
                -- The launch's workspace facts (Credentials-Management.md,
                -- "What the record holds, and how it grows"): not exposure,
                -- so not under the binding's CASEs above. An upsert that
                -- carries facts records them; one that carries none keeps
                -- the row's (the merge bound above already did so).
                workspace_facts = COALESCE(excluded.workspace_facts, sessions.workspace_facts)
            WHERE sessions.org_id = excluded.org_id
            "#
        );
        let sql = portable_conn(&mut *conn, &template);
        let result = sqlx::query(&sql)
            .bind(&record.id)
            .bind(self.tenant.org_id().as_str())
            .bind(self.team.as_ref().map(|t| t.as_str()))
            .bind(&record.task_id)
            .bind(&record.role)
            .bind(&record.project_id)
            .bind(record.repo_id)
            .bind(record.workspace_id)
            .bind(record.agent_id)
            .bind(record.runtime_id)
            .bind(&record.multiplexer_kind)
            .bind(&record.mux_session)
            .bind(record.mux_window)
            .bind(&record.pane_left)
            .bind(&record.pane_right)
            .bind(record.pid_agent)
            .bind(&record.status)
            .bind(&record.log_path)
            .bind(&record.workspace_path)
            .bind(&record.started_at)
            .bind(&record.ended_at)
            .bind(&record.agent_config)
            .bind(&record.runtime_config)
            .bind(record.parent_session_ids.as_deref().unwrap_or("[]"))
            .bind(&record.continues_from)
            .bind(&record.forked_from_session_id)
            .bind(&record.forked_from_moment_id)
            .bind(&record.forked_from_snapshot_id)
            .bind(&record.agentharborfs_branch_id)
            .bind(&record.base_snapshot_id)
            .bind(&record.head_snapshot_id)
            .bind(&record.starting_point_selection_kind)
            .bind(&record.starting_point_artifact_identity)
            .bind(&record.starting_point_fallback_reason)
            .bind(&affinity.associated_account)
            .bind(&affinity.associated_provider)
            .bind(encode_json_list(&affinity.account_lineage)?)
            .bind(encode_optional_json_list(
                affinity.effective_allowed_providers.as_deref(),
            )?)
            .bind(encode_optional_json_list(
                affinity.effective_allowed_accounts.as_deref(),
            )?)
            .bind(encode_json_list(&affinity.history_exposed_repositories)?)
            .bind(record.priority.as_str())
            .bind(record.origin_front_end.as_str())
            .bind(encode_json_list(&affinity.governing_data_sources)?)
            .bind(encode_workspace_facts(affinity.workspace_facts.as_ref())?)
            .execute(&mut *conn)
            .await?;
        if result.rows_affected() != 1 {
            return Err(crate::Error::generic(
                "session id already belongs to another tenant",
            ));
        }
        // The owning hub replica (FHA-M8 G1), in the same transaction, so no
        // replica ever sees this session without its owner: a peer's startup
        // reconciliation would otherwise leave it alone forever, or, before
        // this table existed, interrupt it.
        if let Some(owner_node) = self.owner_node.as_deref() {
            crate::SessionOwnerStore::record_owner_on(&mut *conn, &record.id, owner_node).await?;
        }
        // The session's handle (Session-Handles.md SH-AREQ1), in the same
        // transaction: a refused name rolls the row back with it. Only SQLite
        // stores claim handles in this version (milestone M7 serves them on
        // the hosted plane).
        if !crate::db_time::conn_is_postgres(&mut *conn) {
            crate::session_handles::SessionHandles::claim_for_row(
                &mut *conn,
                self.tenant.org_id().as_str(),
                &record.id,
                record.runtime_config.as_deref(),
            )
            .await?;
        }
        Ok(())
    }

    /// The recording generation of `session_id` in the current tenant
    /// (`sessions.recording_generation`, [`crate::RecordingGenerations`]):
    /// `Some` when only the session's origin node uploads its recording,
    /// under recording generations, so no sub-session's events may be
    /// projected into it (Fleet-Session-Archive.md §3 "Session properties");
    /// `None` for a recording the server ingests from the running session,
    /// and when the tenant has no such session.
    ///
    /// Reads `sessions` only, so it answers on every principal that reads
    /// session rows: a request store in its signed tenant transaction, and
    /// the hosted background worker login through its cross-organization
    /// policy on `sessions`, which holds no grant on the request-signed
    /// `imported_sessions`.
    pub async fn recording_generation(&self, session_id: &str) -> crate::Result<Option<i64>> {
        let mut tx = self.begin_operation().await?;
        let generation = crate::RecordingGenerations::get(
            tx.as_mut(),
            self.tenant.org_id().as_str(),
            session_id,
        )
        .await?;
        tx.commit().await?;
        Ok(generation)
    }

    /// The sessions among `session_ids` that have filesystem snapshots in the
    /// current tenant: a base or head snapshot, an AgentHarborFS branch, or a
    /// snapshot or moment of their own in `fs_snapshots` (the session
    /// timeline's). Derived from the session's snapshot state, never from how
    /// the session was created (Fleet-Session-Archive.md §3 "Session
    /// properties"): an imported session, a direct session and a
    /// continuation have none until one is taken. Ids the tenant does not
    /// hold are left out.
    pub async fn ids_with_filesystem_snapshots(
        &self,
        session_ids: &[String],
    ) -> crate::Result<HashSet<String>> {
        const CHUNK_SIZE: usize = 500;

        let mut tx = self.begin_operation().await?;
        let mut with_snapshots = HashSet::new();
        for chunk in session_ids.chunks(CHUNK_SIZE) {
            if chunk.is_empty() {
                continue;
            }
            let mut sql =
                "SELECT id FROM sessions WHERE CAST(org_id AS TEXT) = ? AND id IN (".to_string();
            for index in 0..chunk.len() {
                if index > 0 {
                    sql.push_str(", ");
                }
                sql.push('?');
            }
            sql.push_str(
                ") AND (COALESCE(head_snapshot_id, '') <> '' \
                 OR COALESCE(base_snapshot_id, '') <> '' \
                 OR COALESCE(agentharborfs_branch_id, '') <> '' \
                 OR EXISTS (SELECT 1 FROM fs_snapshots \
                     WHERE fs_snapshots.session_id = sessions.id \
                     AND CAST(fs_snapshots.org_id AS TEXT) = CAST(sessions.org_id AS TEXT)))",
            );
            let sql = portable_conn(tx.as_mut(), &sql);
            let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
            for session_id in chunk {
                query = query.bind(session_id);
            }
            for row in query.fetch_all(tx.as_mut()).await? {
                with_snapshots.insert(row.try_get("id")?);
            }
        }
        tx.commit().await?;
        Ok(with_snapshots)
    }

    /// Get a session by its ID.
    ///
    /// Only returns the session if it belongs to the current tenant.
    pub async fn get(&self, session_id: &str) -> crate::Result<Option<SessionRecord>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                   forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                   starting_point_selection_kind, starting_point_artifact_identity,
                   starting_point_fallback_reason,
                   associated_account, associated_provider, account_lineage,
                   effective_allowed_providers, effective_allowed_accounts,
                   history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                   workspace_facts
            FROM sessions WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?;
        let record = row.as_ref().map(Self::map_row).transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    /// List sessions belonging to a task.
    ///
    /// Only returns sessions that belong to the current tenant.
    pub async fn list_by_task(&self, task_id: &TaskId) -> crate::Result<Vec<SessionRecord>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                   forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                   starting_point_selection_kind, starting_point_artifact_identity,
                   starting_point_fallback_reason,
                   associated_account, associated_provider, account_lineage,
                   effective_allowed_providers, effective_allowed_accounts,
                   history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                   workspace_facts
            FROM sessions WHERE task_id = ? AND CAST(org_id AS TEXT) = ?
            ORDER BY started_at ASC
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(&task_id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// Helper function to map a database row to a SessionRecord.
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<SessionRecord> {
        Ok(SessionRecord {
            id: row.try_get("id")?,
            task_id: row.try_get("task_id")?,
            role: row.try_get("role")?,
            project_id: row.try_get("project_id")?,
            repo_id: row.try_get("repo_id")?,
            workspace_id: row.try_get("workspace_id")?,
            agent_id: row.try_get("agent_id")?,
            runtime_id: row.try_get("runtime_id")?,
            multiplexer_kind: row.try_get("multiplexer_kind")?,
            mux_session: row.try_get("mux_session")?,
            mux_window: row.try_get("mux_window")?,
            pane_left: row.try_get("pane_left")?,
            pane_right: row.try_get("pane_right")?,
            pid_agent: row.try_get("pid_agent")?,
            status: row.try_get("status")?,
            log_path: row.try_get("log_path")?,
            workspace_path: row.try_get("workspace_path")?,
            started_at: row.try_get("started_at")?,
            ended_at: row.try_get("ended_at")?,
            agent_config: row.try_get("agent_config")?,
            runtime_config: row.try_get("runtime_config")?,
            parent_session_ids: row.try_get("parent_session_ids")?,
            continues_from: row.try_get("continues_from")?,
            forked_from_session_id: row.try_get("forked_from_session_id")?,
            forked_from_moment_id: row.try_get("forked_from_moment_id")?,
            forked_from_snapshot_id: row.try_get("forked_from_snapshot_id")?,
            agentharborfs_branch_id: row.try_get("agentharborfs_branch_id")?,
            base_snapshot_id: row.try_get("base_snapshot_id")?,
            head_snapshot_id: row.try_get("head_snapshot_id")?,
            starting_point_selection_kind: row.try_get("starting_point_selection_kind")?,
            starting_point_artifact_identity: row.try_get("starting_point_artifact_identity")?,
            starting_point_fallback_reason: row.try_get("starting_point_fallback_reason")?,
            associated_account: row.try_get("associated_account")?,
            associated_provider: row.try_get("associated_provider")?,
            account_lineage: decode_json_list(row.try_get("account_lineage")?, "account_lineage")?,
            effective_allowed_providers: decode_optional_json_list(
                row.try_get("effective_allowed_providers")?,
                "effective_allowed_providers",
            )?,
            effective_allowed_accounts: decode_optional_json_list(
                row.try_get("effective_allowed_accounts")?,
                "effective_allowed_accounts",
            )?,
            history_exposed_repositories: decode_json_list(
                row.try_get("history_exposed_repositories")?,
                "history_exposed_repositories",
            )?,
            governing_data_sources: decode_json_list(
                row.try_get("governing_data_sources")?,
                "governing_data_sources",
            )?,
            workspace_facts: decode_workspace_facts(row.try_get("workspace_facts")?)?,
            priority: Self::priority_from_row(row)?,
            // Unlike `priority` this column has no CHECK (an extension's
            // front-end id is open-ended), so a value that does not parse
            // reads `unknown`, which front-ends show no label for.
            origin_front_end: ah_domain_types::OriginFrontEnd::from_stored(
                &row.try_get::<String, _>("origin_front_end")?,
            ),
        })
    }

    /// Decode the `priority` column. The column's CHECK constraint admits only
    /// the four levels, so a value that does not parse means the row was
    /// written around the schema; that is reported, not silently read as
    /// `normal`.
    fn priority_from_row(
        row: &sqlx::any::AnyRow,
    ) -> crate::Result<ah_domain_types::SessionPriority> {
        let raw: String = row.try_get("priority")?;
        raw.parse().map_err(|error: ah_domain_types::ParseSessionPriorityError| {
            crate::Error::Generic(format!("invalid sessions.priority value: {error}"))
        })
    }

    /// Publish a terminal outcome without overwriting other session fields or
    /// an outcome already published by another lifecycle owner. Answers
    /// whether the row changed; [`Self::publish_terminal_status_returning`]
    /// answers what it now reads.
    pub async fn publish_terminal_status(
        &self,
        session_id: &str,
        status: &str,
        ended_at: &str,
    ) -> crate::Result<bool> {
        Ok(self
            .publish_terminal_status_returning(session_id, status, ended_at)
            .await?
            .is_some())
    }

    /// [`Self::publish_terminal_status`], answering the status the row now
    /// reads, or `None` when it did not change (another lifecycle owner had
    /// already ended it, or there is no such row).
    ///
    /// An `interrupted` that reaches a row reading `stopping` is written
    /// `stopped`: the row holds an operator's stop in progress (the daemon
    /// writes `stopping` before it signals a session's launch), and the
    /// recorder or launch that the stop's `SIGTERM` ended reads that signal
    /// as a lost execution because it cannot tell it from a reboot's
    /// (`specs/Session-Activity-States.md` § How an execution ends, decision
    /// 1). Decided in the one statement that writes, so a stop that lands
    /// between a caller's read and this write is still kept.
    pub async fn publish_terminal_status_returning(
        &self,
        session_id: &str,
        status: &str,
        ended_at: &str,
    ) -> crate::Result<Option<String>> {
        if !matches!(
            status,
            "completed"
                | "failed"
                | "cancelled"
                | "stopped"
                | "finished"
                | "reclaimed"
                | "interrupted"
        ) {
            return Err(crate::Error::generic(
                "terminal publication requires terminal status",
            ));
        }
        let mut tx = self.begin_operation().await?;
        // A transaction that will write must write first
        // (`specs/State-Persistence.md`, "Concurrency and Locking"): the
        // `started_at` read below would otherwise hold a read snapshot that a
        // concurrent commit invalidates, and the `UPDATE` after it then fails
        // at once with `SQLITE_BUSY` / `SQLITE_BUSY_SNAPSHOT`, which no busy
        // timeout waits out. The daemon start's reconciliation lost its
        // `interrupted` row write that way while the recording aggregator
        // wrote the same database, leaving the row `running` with its
        // recording interrupted. This statement matches no row, yet SQLite
        // takes the writer lock for it, so the publication waits its turn; on
        // PostgreSQL it locks nothing and the `UPDATE` takes the row lock.
        let lock_sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET status = status WHERE 1 = 0",
        );
        sqlx::query(&lock_sql).execute(tx.as_mut()).await?;
        // No execution ends before it starts: an end earlier than the row's
        // start (a caller's clock, or an end decided before the row existed)
        // is written as the start, so `ended_at < started_at` never reaches
        // a reader (G7, 2026-12-04).
        let started_sql = portable_conn(
            tx.as_mut(),
            "SELECT started_at FROM sessions WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let started_at: Option<String> = sqlx::query(&started_sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?
            .map(|row| row.try_get::<String, _>("started_at"))
            .transpose()?;
        let ended_at = match started_at {
            Some(started_at) if started_after(&started_at, ended_at) => {
                tracing::warn!(
                    session_id,
                    started_at = %started_at,
                    ended_at,
                    "an end earlier than the session's start is written as its start"
                );
                started_at
            }
            _ => ended_at.to_string(),
        };
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET status = CASE WHEN status = 'stopping' AND CAST(? AS TEXT) = 'interrupted' THEN 'stopped' ELSE ? END, ended_at = ? WHERE id = ? AND CAST(org_id AS TEXT) = ? AND status NOT IN ('completed', 'failed', 'cancelled', 'stopped', 'finished', 'reclaimed', 'interrupted') RETURNING status",
        );
        let written = sqlx::query(&sql)
            .bind(status)
            .bind(status)
            .bind(&ended_at)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?
            .map(|row| row.try_get::<String, _>("status"))
            .transpose()?;
        tx.commit().await?;
        Ok(written)
    }

    pub async fn update_status(
        &self,
        session_id: &str,
        status: &str,
        ended_at: Option<&str>,
    ) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE sessions
            SET status = ?, ended_at = ?
            WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        sqlx::query(&sql)
            .bind(status)
            .bind(ended_at)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        forget_route_when_ended(tx.as_mut(), session_id, status, self.keeps_hub_routes()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Atomically move a session from one of `expected` statuses to `status`.
    /// Returns `false` (and changes nothing) when the session is missing or in
    /// another status, so two resumers racing the same `Dormant` session
    /// cannot both claim the `Dormant` → `Resuming` transition.
    pub async fn compare_and_set_status(
        &self,
        session_id: &str,
        expected: &[&str],
        status: &str,
    ) -> crate::Result<bool> {
        if expected.is_empty() {
            return Ok(false);
        }
        let mut tx = self.begin_operation().await?;
        let placeholders = vec!["?"; expected.len()].join(", ");
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE sessions SET status = ? WHERE id = ? AND CAST(org_id AS TEXT) = ? \
                 AND status IN ({placeholders})"
            ),
        );
        let mut query = sqlx::query(&sql)
            .bind(status)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str());
        for expected in expected {
            query = query.bind(*expected);
        }
        let result = query.execute(tx.as_mut()).await?;
        let moved = result.rows_affected() == 1;
        // FHA-M8 (G1): a move into a live status takes ownership in the same
        // transaction, so no hub replica sees the session live without the
        // owner that runs it.
        if moved {
            self.record_live_owner_on(tx.as_mut(), session_id, status).await?;
            forget_route_when_ended(tx.as_mut(), session_id, status, self.keeps_hub_routes())
                .await?;
        }
        tx.commit().await?;
        Ok(moved)
    }

    /// Claim a `queued` session for execution: move it to `provisioning`, only
    /// if it is still `queued`, and in the same transaction make this store's
    /// owner node ([`Self::with_owner_node`]) its owner. Returns whether this
    /// call claimed it.
    ///
    /// The replica whose executor runs a session owns it, whichever replica
    /// inserted it (FHA-M8 G1): any replica's executor may claim a queued row
    /// of the shared database, and the runner and recording then live with
    /// that replica, so only it can tell after a restart whether the session
    /// still runs. Without an owner node this is [`Self::transition_status`].
    pub async fn claim_queued(&self, session_id: &str) -> crate::Result<bool> {
        let Some(owner_node) = self.owner_node.as_deref() else {
            return self.transition_status(session_id, "queued", "provisioning").await;
        };
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET status = 'provisioning' WHERE id = ? \
             AND CAST(org_id AS TEXT) = ? AND status = 'queued'",
        );
        let claimed = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            == 1;
        if claimed {
            crate::SessionOwnerStore::take_on(tx.as_mut(), session_id, owner_node).await?;
        }
        tx.commit().await?;
        Ok(claimed)
    }

    /// Move a session from status `from` to `to`, only if it is still in
    /// `from`. Returns whether this call made the change.
    ///
    /// A compare-and-swap on the status column
    /// ([`Self::compare_and_set_status`]): of two executors claiming the same
    /// queued session — two daemons over one database — exactly one sees
    /// `true` and starts it (Graph-Workflows GW2: an execution session runs
    /// its program at most once per attempt).
    pub async fn transition_status(
        &self,
        session_id: &str,
        from: &str,
        to: &str,
    ) -> crate::Result<bool> {
        self.compare_and_set_status(session_id, &[from], to).await
    }

    /// Set a session's priority, touching no other column.
    ///
    /// The one writer of a priority **change** (`PATCH /api/v1/sessions/{id}`):
    /// a full-row [`Self::update`] built from an older copy of the session
    /// must not be able to undo it, so the REST store carries the stored level
    /// over in its full-row writes and changes it only here. Returns whether a
    /// row of this tenant was updated.
    pub async fn update_priority(
        &self,
        session_id: &str,
        priority: ah_domain_types::SessionPriority,
    ) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET priority = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let result = sqlx::query(&sql)
            .bind(priority.as_str())
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Mark persisted `running` sessions for this tenant as `interrupted`.
    ///
    /// The local daemon calls this once during startup to reconcile session rows
    /// that were owned by a previous daemon process. New sessions created by the
    /// current daemon are not present yet when this runs, so this only affects
    /// stale rows left behind by an unclean shutdown: a crashed daemon or a
    /// rebooted host lost their executions, and nobody decided they stop, so
    /// they are `interrupted`, not `stopped`
    /// (`specs/Session-Activity-States.md` § A stop or a lost execution does
    /// not end a session, NI-OD5). Both are Dormant and resumable.
    pub async fn mark_running_sessions_interrupted(&self, ended_at: &str) -> crate::Result<u64> {
        Ok(self.mark_running_sessions_interrupted_returning_ids(ended_at).await?.len() as u64)
    }

    /// [`Self::mark_running_sessions_interrupted`], answering the ids of the
    /// sessions it interrupted (in id order), so the caller can log each one.
    pub async fn mark_running_sessions_interrupted_returning_ids(
        &self,
        ended_at: &str,
    ) -> crate::Result<Vec<String>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE sessions
            SET status = 'interrupted',
                ended_at = COALESCE(ended_at, ?)
            WHERE CAST(org_id AS TEXT) = ?
              AND status = 'running'
            RETURNING id
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(ended_at)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;
        tx.commit().await?;
        let mut ids = rows
            .iter()
            .map(|row| row.try_get::<String, _>("id"))
            .collect::<Result<Vec<_>, _>>()?;
        ids.sort();
        Ok(ids)
    }

    /// [`Self::mark_running_sessions_interrupted`], except for the sessions in
    /// `spared`: those whose live recorder the daemon may still adopt, and
    /// whose interruption the daemon's grace-aware recording reconciliation
    /// decides (`specs/Auto-Daemonization.md` § Foreground reconnection).
    ///
    /// `ended_at` is when the reconciliation began. A row that started after
    /// it is left `running`: it is not one a previous daemon left, but one
    /// started while this reconciliation ran (a client that launched while
    /// the daemon was starting; G7, 2026-12-04, where a session started 38 s
    /// after the reconciliation began read `interrupted` with an end before
    /// its start). Answers the ids of the sessions it interrupted, in id order.
    pub async fn mark_running_sessions_interrupted_except(
        &self,
        ended_at: &str,
        spared: &std::collections::HashSet<String>,
    ) -> crate::Result<Vec<String>> {
        let mut interrupted = Vec::new();
        for row in self.list_by_status("running").await? {
            if spared.contains(&row.id) || started_after(&row.started_at, ended_at) {
                continue;
            }
            if self.publish_terminal_status(&row.id, "interrupted", ended_at).await? {
                interrupted.push(row.id);
            }
        }
        interrupted.sort();
        Ok(interrupted)
    }

    /// Make `running` again, with no end, every `interrupted` row whose end
    /// precedes its start. No execution ends before it starts, so such an end
    /// is a reconciliation's mistake (a start-up reconciliation that stopped a
    /// session started after it began, before
    /// [`Self::mark_running_sessions_interrupted_except`] left those alone),
    /// not a lost execution. The caller then judges the row as it judges any
    /// running row. Answers the ids reopened, in id order.
    pub async fn reopen_sessions_interrupted_before_they_started(
        &self,
    ) -> crate::Result<Vec<String>> {
        let sql = portable(
            &self.pool,
            "SELECT id, started_at, ended_at FROM sessions \
             WHERE CAST(org_id AS TEXT) = ? AND status = 'interrupted' AND ended_at IS NOT NULL",
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(&self.pool)
            .await?;
        let mut reopened = Vec::new();
        for row in rows {
            let id: String = row.try_get("id")?;
            let started_at: String = row.try_get("started_at")?;
            let ended_at: String = row.try_get("ended_at")?;
            if !started_after(&started_at, &ended_at) {
                continue;
            }
            let mut tx = self.begin_operation().await?;
            let sql = portable_conn(
                tx.as_mut(),
                "UPDATE sessions SET status = 'running', ended_at = NULL \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ? AND status = 'interrupted' AND ended_at = ?",
            );
            let changed = sqlx::query(&sql)
                .bind(&id)
                .bind(self.tenant.org_id().as_str())
                .bind(&ended_at)
                .execute(tx.as_mut())
                .await?
                .rows_affected();
            tx.commit().await?;
            if changed == 1 {
                reopened.push(id);
            }
        }
        reopened.sort();
        Ok(reopened)
    }

    /// Make an `interrupted` session `running` again and clear its end: the
    /// daemon adopted it when its recorder reconnected after a daemon restart,
    /// and only the restart's reconciliation had interrupted it
    /// (`specs/Auto-Daemonization.md` § Foreground reconnection). A `stopped`
    /// row is revived too, because a daemon before NI-OD5 wrote its restart's
    /// reconciliation as `stopped`; the caller decides that only a
    /// reconciliation ended the session (the recording's
    /// `daemon_restart_stopped` mark), so a deliberate stop is not revived.
    /// Leaves any other status alone. Returns whether the row changed.
    pub async fn revive_interrupted_session(&self, session_id: &str) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET status = 'running', ended_at = NULL \
             WHERE id = ? AND CAST(org_id AS TEXT) = ? \
             AND status IN ('interrupted', 'stopped')",
        );
        let result = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        let revived = result.rows_affected() == 1;
        if revived {
            self.record_live_owner_on(tx.as_mut(), session_id, "running").await?;
        }
        tx.commit().await?;
        Ok(revived)
    }

    /// When this store has an owner node ([`Self::with_owner_node`]) and
    /// `status` is live (`provisioning`, `running` or `resuming`), make the
    /// owner node the owner of `session_id` on `conn`, the transaction of the
    /// move (FHA-M8 G1: every path that makes a session live records its
    /// owner in that transaction). Nothing otherwise.
    async fn record_live_owner_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
        status: &str,
    ) -> crate::Result<()> {
        if let Some(owner_node) = self.owner_node.as_deref() {
            if LIVE_ACCOUNT_SESSION_STATUSES.contains(&status) {
                crate::SessionOwnerStore::take_on(conn, session_id, owner_node).await?;
            }
        }
        Ok(())
    }

    /// Mark active VM/devcontainer launch sessions for this tenant as failed.
    ///
    /// VM sessions are owned by the daemon process that minted their bootstrap
    /// token and held the executor pull-RPC route. If that daemon is replaced,
    /// any persisted VM session still in `provisioning` or `running` is orphaned:
    /// the old request future and presence registry are gone, so the session can
    /// no longer progress to a truthful terminal state.
    /// [`Self::mark_active_vm_sessions_failed`], limited to the sessions in
    /// `only` when it is `Some`: a hub replica fails only the VM sessions it
    /// owns, never a peer's (FHA-M8 G1). `None` fails every one, as a
    /// single-node server does.
    pub async fn mark_active_vm_sessions_failed_among(
        &self,
        ended_at: &str,
        only: Option<&std::collections::HashSet<String>>,
    ) -> crate::Result<u64> {
        let Some(only) = only else {
            return self.mark_active_vm_sessions_failed(ended_at).await;
        };
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE sessions
            SET status = 'failed',
                ended_at = COALESCE(ended_at, ?)
            WHERE CAST(org_id AS TEXT) = ?
              AND id = ?
              AND id LIKE 'vm-session-%'
              AND status IN ('provisioning', 'running')
            "#,
        );
        let mut failed = 0;
        for session_id in only {
            failed += sqlx::query(&sql)
                .bind(ended_at)
                .bind(self.tenant.org_id().as_str())
                .bind(session_id)
                .execute(tx.as_mut())
                .await?
                .rows_affected();
        }
        tx.commit().await?;
        Ok(failed)
    }

    pub async fn mark_active_vm_sessions_failed(&self, ended_at: &str) -> crate::Result<u64> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE sessions
            SET status = 'failed',
                ended_at = COALESCE(ended_at, ?)
            WHERE CAST(org_id AS TEXT) = ?
              AND id LIKE 'vm-session-%'
              AND status IN ('provisioning', 'running')
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(ended_at)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        let rows_affected = result.rows_affected();
        tx.commit().await?;
        Ok(rows_affected)
    }

    /// Persist a reported model without changing launch identity or lifecycle fields.
    ///
    /// The read and the rewrite share one transaction that holds the row's
    /// write lock, so a concurrent writer cannot interleave between them.
    pub async fn update_selected_model(&self, session_id: &str, model: &str) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        self.lock_session_row(tx.as_mut(), session_id).await?;
        if let Some(raw) = self.agent_config_on(tx.as_mut(), session_id).await? {
            let mut choice: ah_domain_types::AgentChoice = serde_json::from_str(&raw)?;
            choice.model = model.to_owned();
            self.write_agent_config_on(tx.as_mut(), session_id, &serde_json::to_string(&choice)?)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Take the row's write lock before reading it. A self-assignment is a
    /// portable lock: SQLite acquires the database write lock, PostgreSQL the
    /// row lock, and both are held until the transaction ends.
    async fn lock_session_row(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "UPDATE sessions SET agent_config = agent_config WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    async fn agent_config_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable_conn(
            conn,
            "SELECT agent_config FROM sessions WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let config = sqlx::query_scalar::<_, Option<String>>(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(&mut *conn)
            .await?;
        Ok(config.flatten())
    }

    async fn write_agent_config_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
        config: &str,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "UPDATE sessions SET agent_config = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        sqlx::query(&sql)
            .bind(config)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Update agent metadata without overwriting concurrent lifecycle changes.
    pub async fn update_agent_config(&self, session_id: &str, config: &str) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        self.write_agent_config_on(tx.as_mut(), session_id, config).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Set the row's `started_at` to `started_at` (RFC 3339) only while it
    /// holds the epoch (1970-01-01), which is no start: a daemon registered
    /// that when an event without a time of its own read as 1970. A start
    /// the row already knows is never replaced. Returns whether it was set.
    pub async fn replace_epoch_started_at(
        &self,
        session_id: &str,
        started_at: &str,
    ) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET started_at = ? \
             WHERE id = ? AND CAST(org_id AS TEXT) = ? AND started_at LIKE '1970-01-01T%'",
        );
        let updated = sqlx::query(&sql)
            .bind(started_at)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(updated > 0)
    }

    /// Replace the row's `runtime_config` alone, leaving its lifecycle and
    /// agent columns as they are: a direct session's re-registration
    /// (`PUT /api/v1/sessions/{id}/direct`) rewrites the host and description
    /// it stores there.
    pub async fn update_runtime_config(&self, session_id: &str, config: &str) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET runtime_config = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        sqlx::query(&sql)
            .bind(config)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Count the sessions currently **live** on each account, for
    /// `ah_credentials::selection::AccountCandidate::concurrent_sessions`
    /// (`specs/Credentials-Management.md` § Durable Persistence and Lifecycle
    /// Preservation: "the live daemon session registry ... queries active
    /// (`Live` / `Resuming`) sessions per account").
    ///
    /// A session counts against its `associated_account` while its status is
    /// one of [`LIVE_ACCOUNT_SESSION_STATUSES`]; a finished, failed, stopped or
    /// parked (`Dormant`) session holds no slot. Accounts with no live session
    /// are absent from the map (a count of zero).
    pub async fn live_account_session_counts(&self) -> crate::Result<HashMap<String, u32>> {
        let mut tx = self.begin_operation().await?;
        let placeholders = vec!["?"; LIVE_ACCOUNT_SESSION_STATUSES.len()].join(", ");
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            SELECT associated_account, COUNT(*) AS live_sessions
            FROM sessions
            WHERE CAST(org_id AS TEXT) = ?
              AND associated_account IS NOT NULL
              AND status IN ({placeholders})
            GROUP BY associated_account
            "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        for status in LIVE_ACCOUNT_SESSION_STATUSES {
            query = query.bind(*status);
        }
        let rows = query.fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        let mut counts = HashMap::with_capacity(rows.len());
        for row in rows {
            let account: String = row.try_get(0)?;
            let count: i64 = row.try_get(1)?;
            counts.insert(account, u32::try_from(count).unwrap_or(u32::MAX));
        }
        Ok(counts)
    }

    /// The session's persisted account affinity, or `None` when the session
    /// is not in this tenant.
    pub async fn account_affinity(
        &self,
        session_id: &str,
    ) -> crate::Result<Option<ah_domain_types::SessionAccountAffinity>> {
        Ok(self.get(session_id).await?.map(|record| record.account_affinity()))
    }

    /// Persist a session's whole account affinity (its binding, lineage and
    /// repository LLM policy), leaving every other column untouched. Returns
    /// `false` when no row of this tenant has `session_id`.
    ///
    /// The exposure record only grows (`specs/Credentials-Management.md`,
    /// "History exposure, in general"): the affinity is merged into the
    /// row's ([`Self::affinity_merged_with_row_on`]), so the repositories and
    /// data sources already on the row are kept and the allow-lists only
    /// narrow, whatever the caller's affinity was read from. SDS7: the binding
    /// being written must satisfy every data source in the merged governing
    /// set; otherwise nothing is written and the call fails with
    /// [`crate::Error::DataSourcePolicy`] (`disjoint-data-source-policy`).
    pub async fn record_account_affinity(
        &self,
        session_id: &str,
        affinity: &ah_domain_types::SessionAccountAffinity,
    ) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        self.lock_session_row(tx.as_mut(), session_id).await?;
        let merged = self.affinity_merged_with_row_on(tx.as_mut(), session_id, affinity).await?;
        refuse_binding_outside_governing_sources(&merged, None)?;
        let written = self.write_account_affinity_on(tx.as_mut(), session_id, &merged).await?;
        tx.commit().await?;
        Ok(written)
    }

    /// Record the workspace facts of a launch of the session (the
    /// repositories the workspace includes, and whether the session's view is
    /// a subset of it) on its row, beside the exposure set
    /// (`specs/Credentials-Management.md`, "What the record holds, and how it
    /// grows"). A launch records its own facts, so they replace any an
    /// earlier launch of the session recorded (a resume launches again); the
    /// exposure set, the allow-lists and the binding are left as the row has
    /// them, so recording the facts never changes which accounts may take the
    /// session over. Returns `false` when no row of this tenant has
    /// `session_id`.
    pub async fn record_workspace_facts(
        &self,
        session_id: &str,
        facts: &ah_domain_types::WorkspaceFacts,
    ) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        self.lock_session_row(tx.as_mut(), session_id).await?;
        let Some(mut affinity) = self.affinity_on(tx.as_mut(), session_id).await? else {
            tx.commit().await?;
            return Ok(false);
        };
        affinity.workspace_facts = Some(facts.clone());
        let written = self.write_account_affinity_on(tx.as_mut(), session_id, &affinity).await?;
        tx.commit().await?;
        Ok(written)
    }

    /// The session's affinity read on `conn` (inside a transaction that
    /// already holds the row's lock), or `None` for an unknown session.
    async fn affinity_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> crate::Result<Option<ah_domain_types::SessionAccountAffinity>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SESSION_AFFINITY_COLUMNS} FROM sessions \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(affinity_from_row).transpose()
    }

    /// `incoming` merged into the affinity the session's row holds, read on
    /// `conn` (inside a transaction that already holds the row's lock): the
    /// one place every whole-affinity write ([`Self::record_account_affinity`]
    /// and the upsert in [`Self::insert_on`]) applies
    /// `specs/Credentials-Management.md`, "History exposure, in general" —
    /// the exposure record grows and never shrinks
    /// ([`ah_domain_types::SessionAccountAffinity::keep_exposure_of`]: exposed
    /// repositories and governing data sources are unioned, the allow-lists
    /// only narrow). The binding is `incoming`'s. `incoming` as given when the
    /// session has no row yet.
    async fn affinity_merged_with_row_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
        incoming: &ah_domain_types::SessionAccountAffinity,
    ) -> crate::Result<ah_domain_types::SessionAccountAffinity> {
        let mut merged = incoming.clone();
        if let Some(stored) = self.affinity_on(conn, session_id).await? {
            merged.keep_exposure_of(&stored);
        }
        Ok(merged)
    }

    /// SDS7: add a data source to the session's governing set when its content
    /// is read (`specs/Sensitive-Data-Sources.md` § "Session availability",
    /// condition 3), under the session row's write lock.
    ///
    /// The same lock serializes [`Self::record_account_switch`], so a read and
    /// a credential switch cannot interleave: either the read lands first and
    /// the switch is then refused, or the switch lands first and the read is
    /// then judged against the new account. Returns whether the governing set
    /// changed.
    ///
    /// # Errors
    ///
    /// [`crate::Error::DataSourcePolicy`] when the session's bound account is
    /// outside the source's allowed set, no account is bound and the source
    /// restricts one, or the source's sets do not intersect the session's
    /// (`disjoint-data-source-policy`); nothing is written then. A generic
    /// error for an unknown session.
    pub async fn record_data_source_read(
        &self,
        session_id: &str,
        governance: &ah_domain_types::DataSourceGovernance,
    ) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        self.lock_session_row(tx.as_mut(), session_id).await?;
        let mut affinity = self.affinity_on(tx.as_mut(), session_id).await?.ok_or_else(|| {
            crate::Error::generic(format!(
                "cannot record a data-source read for unknown session {session_id}"
            ))
        })?;
        let changed = affinity
            .govern_data_source(governance.clone())
            .map_err(crate::Error::DataSourcePolicy)?;
        if changed {
            self.write_account_affinity_on(tx.as_mut(), session_id, &affinity).await?;
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Atomically re-bind a session to `to_account`, appending the switch to
    /// its lineage (`SessionAccountSwitched`; used by the resume fallback, the
    /// `switch-os` `--allow-account-switch` path and `RAR5`'s runtime
    /// switcher). The read and the write share one transaction holding the
    /// row's write lock, so concurrent switches serialize and none is lost.
    ///
    /// Returns the account the session was bound to before, or `Ok(None)` for
    /// an unbound session; [`crate::Error`] when the session does not exist.
    /// Switching to the account already bound is a no-op.
    ///
    /// SDS7: a switch to an account outside any data source in the session's
    /// governing set is refused with [`crate::Error::DataSourcePolicy`] and
    /// changes nothing, whoever asks for it (`specs/Sensitive-Data-Sources.md`
    /// § "Session availability": "Credential switching, forks and
    /// sub-sessions stay within it").
    pub async fn record_account_switch(
        &self,
        session_id: &str,
        to_account: &str,
        provider: Option<&str>,
        reason: ah_domain_types::AccountLineageReason,
        at_ms: u64,
    ) -> crate::Result<Option<String>> {
        let mut tx = self.begin_operation().await?;
        self.lock_session_row(tx.as_mut(), session_id).await?;
        let mut affinity = self.affinity_on(tx.as_mut(), session_id).await?.ok_or_else(|| {
            crate::Error::generic(format!(
                "cannot switch the account of unknown session {session_id}"
            ))
        })?;
        let previous = affinity.associated_account.clone();
        affinity.switch_to(to_account, provider.map(str::to_owned), reason, at_ms);
        refuse_binding_outside_governing_sources(&affinity, provider)?;
        self.write_account_affinity_on(tx.as_mut(), session_id, &affinity).await?;
        tx.commit().await?;
        Ok(previous)
    }

    async fn write_account_affinity_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
        affinity: &ah_domain_types::SessionAccountAffinity,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            r#"
            UPDATE sessions
            SET associated_account = ?, associated_provider = ?, account_lineage = ?,
                effective_allowed_providers = ?, effective_allowed_accounts = ?,
                history_exposed_repositories = ?, governing_data_sources = ?,
                workspace_facts = ?
            WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(&affinity.associated_account)
            .bind(&affinity.associated_provider)
            .bind(encode_json_list(&affinity.account_lineage)?)
            .bind(encode_optional_json_list(
                affinity.effective_allowed_providers.as_deref(),
            )?)
            .bind(encode_optional_json_list(
                affinity.effective_allowed_accounts.as_deref(),
            )?)
            .bind(encode_json_list(&affinity.history_exposed_repositories)?)
            .bind(encode_json_list(&affinity.governing_data_sources)?)
            .bind(encode_workspace_facts(affinity.workspace_facts.as_ref())?)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Update a session record with all fields.
    ///
    /// Only updates the session if it belongs to the current tenant.
    ///
    /// Callers write back a row they read earlier, so the row's acknowledged
    /// model (see [`Self::update_selected_model`]) is kept: a lifecycle write
    /// must not revert it to the launch placeholder it was read with.
    ///
    /// The account-affinity columns are **not** written here: a lifecycle
    /// write of a row read earlier must never revert a binding or lineage
    /// recorded since (a resume fallback, a `switch-os` rebinding, a runtime
    /// switch). They change only through [`Self::record_account_affinity`] and
    /// [`Self::record_account_switch`] (and an [`Self::insert`] that carries a
    /// binding of its own).
    pub async fn update(&self, record: &SessionRecord) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        self.lock_session_row(tx.as_mut(), &record.id).await?;
        let persisted = self.agent_config_on(tx.as_mut(), &record.id).await?;
        let agent_config =
            keep_acknowledged_model(record.agent_config.as_deref(), persisted.as_deref());
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE sessions
            SET task_id = ?, role = ?, project_id = ?, repo_id = ?, workspace_id = ?, agent_id = ?, runtime_id = ?,
                multiplexer_kind = ?, mux_session = ?, mux_window = ?, pane_left = ?,
                pane_right = ?, pid_agent = ?, status = ?, log_path = ?, workspace_path = ?,
                started_at = ?, ended_at = ?, agent_config = ?, runtime_config = ?,
                parent_session_ids = ?, continues_from = ?, forked_from_session_id = ?,
                forked_from_moment_id = ?, forked_from_snapshot_id = ?, agentharborfs_branch_id = ?,
                base_snapshot_id = ?, head_snapshot_id = ?,
                starting_point_selection_kind = ?,
                starting_point_artifact_identity = ?,
                starting_point_fallback_reason = ?,
                priority = ?
            WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        sqlx::query(&sql)
            .bind(&record.task_id)
            .bind(&record.role)
            .bind(&record.project_id)
            .bind(record.repo_id)
            .bind(record.workspace_id)
            .bind(record.agent_id)
            .bind(record.runtime_id)
            .bind(&record.multiplexer_kind)
            .bind(&record.mux_session)
            .bind(record.mux_window)
            .bind(&record.pane_left)
            .bind(&record.pane_right)
            .bind(record.pid_agent)
            .bind(&record.status)
            .bind(&record.log_path)
            .bind(&record.workspace_path)
            .bind(&record.started_at)
            .bind(&record.ended_at)
            .bind(&agent_config)
            .bind(&record.runtime_config)
            .bind(record.parent_session_ids.as_deref().unwrap_or("[]"))
            .bind(&record.continues_from)
            .bind(&record.forked_from_session_id)
            .bind(&record.forked_from_moment_id)
            .bind(&record.forked_from_snapshot_id)
            .bind(&record.agentharborfs_branch_id)
            .bind(&record.base_snapshot_id)
            .bind(&record.head_snapshot_id)
            .bind(&record.starting_point_selection_kind)
            .bind(&record.starting_point_artifact_identity)
            .bind(&record.starting_point_fallback_reason)
            .bind(record.priority.as_str())
            .bind(&record.id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Delete a session by its ID.
    ///
    /// Only deletes the session if it belongs to the current tenant.
    ///
    /// Deleting a session is what **ends** it (`specs/Executor-Enrollment.md`
    /// §3.1.1, D8; §6.3): its placement on an organization's executor
    /// (`hosted_executor_assignments`, which routes every post-run surface to
    /// that executor) goes with it. So the session's `EndSession` command is
    /// enqueued in this same transaction, before the row and its placement
    /// are deleted: a guest-mode host then destroys the session's guest. A
    /// session that was never placed enqueues nothing, and a delete that
    /// removes no row enqueues nothing either.
    pub async fn delete(&self, session_id: &str) -> crate::Result<()> {
        self.delete_session_row(session_id, false).await
    }

    /// [`Self::delete`], and record the deletion in `session_deletions` in
    /// the same transaction: a single-user server's durable record that the
    /// session was deleted, which it reads back when it starts
    /// ([`recorded_session_deletions`]), so leftover material (a late event,
    /// a snapshot record) never finds the session again and a re-registration
    /// is refused. Only a server that keeps the table calls it (no hosted
    /// login holds authority on it).
    pub async fn delete_and_record(&self, session_id: &str) -> crate::Result<()> {
        self.delete_session_row(session_id, true).await
    }

    async fn delete_session_row(&self, session_id: &str, record: bool) -> crate::Result<()> {
        use crate::session_git_state::Store;
        let removed = self.get(session_id).await?;
        let inspection = self
            .inspection_load(session_id)
            .await
            .map_err(|e| crate::Error::generic(e.to_string()))?;
        let mut tx = self.begin_operation().await?;
        // A transaction that will write must write first
        // (`specs/State-Persistence.md`, "Concurrency and Locking"). The
        // placement lookup below reads before the row's `DELETE` writes, and a
        // deferred SQLite transaction that reads first holds a read snapshot
        // that any concurrent commit invalidates: promoting it to a writer
        // then fails at once with `SQLITE_BUSY` / `SQLITE_BUSY_SNAPSHOT`, which
        // no busy timeout waits out, and `DELETE /api/v1/sessions/{id}`
        // answered 500. This statement matches no row (`WHERE 1 = 0`), as
        // `PolicyDecisionLogStore::lock_chain_on` does, yet SQLite takes the
        // writer lock for it, so the delete waits its turn. On PostgreSQL it
        // locks nothing: the `DELETE` below takes the row lock.
        let lock_sql = portable_conn(
            tx.as_mut(),
            "UPDATE sessions SET status = status WHERE 1 = 0",
        );
        sqlx::query(&lock_sql).execute(tx.as_mut()).await?;
        crate::hosted_executor_assignments::end_session_in_tx(
            &mut tx,
            session_id,
            Some(self.tenant.org_id().as_str()),
        )
        .await?;
        let sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM sessions WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let deleted = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        // Its stored events go with it, in the same transaction: a server
        // finds a session it holds no row for by its events (the REST
        // server's legacy lookup), so events left behind brought a deleted
        // session back on a server with no recordings directory to mark the
        // deletion in
        // (`issues/2026-12-05-a-deleted-session-comes-back-on-a-server-without-a-recordings-directory.org`).
        // A server that records deletions (a single-user one, one
        // organization) also deletes and records a session it holds only by
        // its events, which no row names; otherwise only a session whose row
        // this tenant deleted loses its events, as a delete by id alone could
        // reach another organization's.
        if deleted > 0 || record {
            let sql = portable_conn(
                tx.as_mut(),
                "DELETE FROM session_events WHERE session_id = ?",
            );
            sqlx::query(&sql).bind(session_id).execute(tx.as_mut()).await?;
            if record {
                let sql = portable_conn(
                    tx.as_mut(),
                    "INSERT INTO session_deletions (session_id, org_id, deleted_at) VALUES (?, ?, ?) \
                     ON CONFLICT (session_id) DO NOTHING",
                );
                sqlx::query(&sql)
                    .bind(session_id)
                    .bind(self.tenant.org_id().as_str())
                    .bind(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                    .execute(tx.as_mut())
                    .await?;
            }
        }
        if deleted == 0 && !record {
            // Nothing of this tenant's was deleted: nothing ended either.
            tx.rollback().await?;
        } else {
            tx.commit().await?;
        }
        if let Some(workspace) = removed.and_then(|row| row.workspace_path) {
            let id = session_id.to_owned();
            tokio::task::spawn_blocking(move || {
                crate::session_git_state::cleanup_legacy(std::path::Path::new(&workspace), &id)
            })
            .await
            .map_err(|error| crate::Error::generic(error.to_string()))?
            .map_err(|error| crate::Error::generic(error.to_string()))?;
        }
        if let Some(value) = inspection {
            crate::session_git_state::remove_refs(value)
                .await
                .map_err(|e| crate::Error::generic(e.to_string()))?;
        }
        Ok(())
    }

    /// List all sessions ordered by start time (newest first).
    ///
    /// Only returns sessions that belong to the current tenant.
    pub async fn list(&self) -> crate::Result<Vec<SessionRecord>> {
        let mut tx = self.begin_operation().await?;
        // Org-Team OT4 active-team sub-scope: when a team is active, narrow to the
        // team's rows plus org-level (team_id IS NULL) rows.
        let team_clause = if self.team.is_some() {
            " AND (team_id = ? OR team_id IS NULL)"
        } else {
            ""
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            SELECT id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                   forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                   starting_point_selection_kind, starting_point_artifact_identity,
                   starting_point_fallback_reason,
                   associated_account, associated_provider, account_lineage,
                   effective_allowed_providers, effective_allowed_accounts,
                   history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                   workspace_facts
            FROM sessions
            WHERE CAST(org_id AS TEXT) = ?{team_clause}
            ORDER BY started_at DESC
            "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str().to_string());
        }
        let rows = query.fetch_all(tx.as_mut()).await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// List sessions with the given status ordered by start time (newest first).
    ///
    /// Only returns sessions that belong to the current tenant. This uses the
    /// `sessions(org_id, status)` index and is intended for dashboard and
    /// monitoring paths that commonly ask for only active sessions.
    pub async fn list_by_status(&self, status: &str) -> crate::Result<Vec<SessionRecord>> {
        let mut tx = self.begin_operation().await?;
        // Org-Team OT4 active-team sub-scope (team rows plus org-level rows).
        let team_clause = if self.team.is_some() {
            " AND (team_id = ? OR team_id IS NULL)"
        } else {
            ""
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            SELECT id, task_id, role, project_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   parent_session_ids, continues_from, forked_from_session_id, forked_from_moment_id,
                   forked_from_snapshot_id, agentharborfs_branch_id, base_snapshot_id, head_snapshot_id,
                   starting_point_selection_kind, starting_point_artifact_identity,
                   starting_point_fallback_reason,
                   associated_account, associated_provider, account_lineage,
                   effective_allowed_providers, effective_allowed_accounts,
                   history_exposed_repositories, priority, origin_front_end, governing_data_sources,
                   workspace_facts
            FROM sessions
            WHERE CAST(org_id AS TEXT) = ?{team_clause} AND status = ?
            ORDER BY started_at DESC
            "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str().to_string());
        }
        let rows = query.bind(status).fetch_all(tx.as_mut()).await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// Return true when an active or resumable session references the
    /// starting-point record id.
    pub async fn starting_point_in_use(&self, starting_point_id: &str) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT COUNT(*)
            FROM sessions
            WHERE CAST(org_id AS TEXT) = ?
              AND base_snapshot_id = ?
              AND status IN (
                  'queued', 'provisioning', 'running', 'pausing', 'paused', 'resuming',
                  'stopping',
                  -- `paused_by_budget` holds its working tree until a budget
                  -- approval resumes it (`specs/Spend-Circuit-Breakers.md`).
                  'paused_by_budget',
                  -- `stopped` and `interrupted` are dormant and resumable: a
                  -- deliberate stop or a lost execution neither ends the
                  -- session nor releases its resources
                  -- (`specs/Agent-Session-Supervision.md` SS-6), so the clone
                  -- a resume needs must keep its origin.
                  'stopped', 'interrupted',
                  -- `finished` means the WORK ended and this session's resources have
                  -- NOT been released, so it is still in use. It is the one terminal
                  -- status on this list, and leaving it off is how a starting point
                  -- gets tombstoned out from under a clone a finished session is
                  -- still holding. `reclaimed` is deliberately absent: it means the
                  -- resources went back.
                  'finished'
              )
            "#,
        );
        let count: i64 = sqlx::query_scalar(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(starting_point_id)
            .fetch_one(tx.as_mut())
            .await?;
        let in_use = count > 0;
        tx.commit().await?;
        Ok(in_use)
    }

    /// Return true when an active or resumable session references an immutable
    /// image artifact identity.
    pub async fn starting_point_artifact_in_use(
        &self,
        artifact_identity: &str,
    ) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT COUNT(*)
            FROM sessions
            WHERE CAST(org_id AS TEXT) = ?
              AND starting_point_artifact_identity = ?
              AND status IN (
                  'queued', 'provisioning', 'running', 'pausing', 'paused', 'resuming',
                  'stopping',
                  -- `paused_by_budget` holds its working tree until a budget
                  -- approval resumes it (`specs/Spend-Circuit-Breakers.md`).
                  'paused_by_budget',
                  -- `stopped` and `interrupted` are dormant and resumable: a
                  -- deliberate stop or a lost execution neither ends the
                  -- session nor releases its resources
                  -- (`specs/Agent-Session-Supervision.md` SS-6), so the clone
                  -- a resume needs must keep its origin.
                  'stopped', 'interrupted',
                  -- `finished` means the WORK ended and this session's resources have
                  -- NOT been released, so it is still in use. It is the one terminal
                  -- status on this list, and leaving it off is how a starting point
                  -- gets tombstoned out from under a clone a finished session is
                  -- still holding. `reclaimed` is deliberately absent: it means the
                  -- resources went back.
                  'finished'
              )
            "#,
        );
        let count: i64 = sqlx::query_scalar(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(artifact_identity)
            .fetch_one(tx.as_mut())
            .await?;
        let in_use = count > 0;
        tx.commit().await?;
        Ok(in_use)
    }
}

/// Per-session AHR recording index row.
///
/// Tracks the server-side high-water-mark and finalization state for
/// the Dev-VM-Sessions M3 streaming endpoints
/// (`POST /api/v1/sessions/{id}/recording/{append,finalize}`).
/// See `specs/Dev-VM-Sessions.md` and the
/// `recordings_index` table schema in `schema.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingsIndexRecord {
    pub session_id: String,
    pub events_ahr_path: String,
    /// Max `event_idx` durably appended so far.  `0` means no records
    /// have been accepted yet.
    pub acknowledged_seq: i64,
    /// `false` until `finalize` succeeds.
    pub finalized: bool,
    /// `Some(n)` after finalize succeeds (`n == acknowledged_seq`).
    pub final_event_seq: Option<i64>,
    /// RFC-3339 timestamp the finalize succeeded at.
    pub finalized_at: Option<String>,
}

/// `incoming` with the model of `persisted` when `incoming` still carries the
/// `default` launch placeholder and `persisted` records an acknowledged choice
/// (anything but that placeholder). Any model `incoming` names itself is a
/// choice of its own and is written as given.
fn keep_acknowledged_model(incoming: Option<&str>, persisted: Option<&str>) -> Option<String> {
    let acknowledged = persisted
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|config| config.get("model")?.as_str().map(str::to_owned))
        .filter(|model| !model.trim().is_empty() && model != "default");
    let (Some(raw), Some(model)) = (incoming, acknowledged) else {
        return incoming.map(str::to_owned);
    };
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(mut config) if config.get("model").and_then(|m| m.as_str()) == Some("default") => {
            config["model"] = serde_json::Value::String(model);
            Some(config.to_string())
        }
        _ => Some(raw.to_owned()),
    }
}

/// Test-only helper: insert a minimal `sessions` row with the given
/// id under the default tenant.  Used by REST integration tests that
/// exercise the recording endpoints without going through the
/// `POST /api/v1/sessions` task flow.  Idempotent (`INSERT OR IGNORE`).
///
/// Not gated behind `#[cfg(test)]` because the call site lives in a
/// different crate's tests.  Production code MUST NOT use this — go
/// through `SessionStore::create_session` instead.
pub async fn test_insert_minimal_session_row(
    pool: &AnyPool,
    session_id: &str,
    org_id: &str,
) -> crate::Result<()> {
    sqlx::query(
        r#"
        INSERT INTO sessions
            (id, org_id, status, started_at)
        VALUES
            (?, ?, 'running', strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        ON CONFLICT(id) DO NOTHING
        "#,
    )
    .bind(session_id)
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Database operations for the `recordings_index` table.
///
/// This store is intentionally **not** tenant-scoped at the DB layer:
/// the REST handler enforces tenant authorization via the
/// `SessionStore` trait before consulting this table. Session ids are
/// UUIDs and thus globally unique.
pub struct RecordingsIndexStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> RecordingsIndexStore<'a> {
    /// Create a new RecordingsIndexStore over the given connection pool.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// The statement [`Self::get`] runs, before its placeholder is translated
    /// to the pool's dialect: one lookup by the primary key. Public so the
    /// query-plan tests of the import's held lookup check what it runs.
    pub const GET_SQL: &'static str = r#"
            SELECT session_id, events_ahr_path, acknowledged_seq,
                   finalized, final_event_seq, finalized_at
            FROM recordings_index
            WHERE session_id = ?
            "#;

    /// Look up a session's recording index row, if any.
    pub async fn get(&self, session_id: &str) -> crate::Result<Option<RecordingsIndexRecord>> {
        let sql = portable(self.pool, Self::GET_SQL).await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(self.pool).await?;

        match row {
            None => Ok(None),
            Some(row) => Ok(Some(RecordingsIndexRecord {
                session_id: row.try_get(0)?,
                events_ahr_path: row.try_get(1)?,
                acknowledged_seq: row.try_get(2)?,
                finalized: {
                    let raw: i64 = row.try_get(3)?;
                    raw != 0
                },
                final_event_seq: row.try_get(4)?,
                finalized_at: row.try_get(5)?,
            })),
        }
    }

    /// Insert a fresh index row for a session (idempotent).  Used by
    /// the REST `recording/append` handler on the first batch and by
    /// tests that need to pre-register the recording.  If a row
    /// already exists it is left untouched.
    ///
    /// The row is read first and inserted only when missing: an append to a
    /// session already under way costs a read, not a write transaction on
    /// SQLite's single writer (Hub Hot-Path Performance HHP-M5, audit row
    /// I3).
    pub async fn ensure_row(
        &self,
        session_id: &str,
        events_ahr_path: &str,
    ) -> crate::Result<RecordingsIndexRecord> {
        if let Some(row) = self.get(session_id).await? {
            return Ok(row);
        }
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO recordings_index
                (session_id, events_ahr_path, acknowledged_seq, finalized,
                 final_event_seq, finalized_at)
            VALUES (?, ?, 0, 0, NULL, NULL)
            ON CONFLICT(session_id) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(session_id)
            .bind(events_ahr_path)
            .execute(self.pool)
            .await?;

        // Re-read to return the canonical state (which may already have
        // been finalized by a concurrent caller).
        self.get(session_id)
            .await?
            .ok_or_else(|| crate::Error::generic("recordings_index row missing after insert"))
    }

    /// Bump the high-water-mark for a session.  Skipped silently if
    /// the new value is not greater than the existing one (which makes
    /// the call idempotent under re-posts of overlapping batches).
    pub async fn bump_acknowledged_seq(&self, session_id: &str, new_seq: i64) -> crate::Result<()> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE recordings_index
            SET acknowledged_seq = ?
            WHERE session_id = ? AND acknowledged_seq < ?
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(new_seq)
            .bind(session_id)
            .bind(new_seq)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Mark a session's recording as finalized.
    ///
    /// The caller is responsible for verifying that
    /// `final_event_seq == acknowledged_seq` first (and returning 409
    /// if they disagree).  This method just writes the state.
    pub async fn mark_finalized(
        &self,
        session_id: &str,
        final_event_seq: i64,
        finalized_at_rfc3339: &str,
    ) -> crate::Result<()> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE recordings_index
            SET finalized = 1,
                final_event_seq = ?,
                finalized_at = ?
            WHERE session_id = ?
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(final_event_seq)
            .bind(finalized_at_rfc3339)
            .bind(session_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Reset a session's recording to empty: the high-water-mark back to 0
    /// and the recording open again (Fleet-Session-Archive.md §3, "The key":
    /// a re-import truncates the recording and accepts a full re-upload).
    ///
    /// A missing row is not an error: the first append creates it at 0. See
    /// [`Self::truncate_on`] for the form the import registration uses.
    pub async fn truncate(&self, session_id: &str) -> crate::Result<()> {
        let mut conn = self.pool.acquire().await?;
        Self::truncate_on(&mut conn, session_id).await
    }

    /// [`Self::truncate`] on a caller-owned connection, normally the
    /// transaction that also stores the re-imported session's new native-file
    /// values: the reset then commits or rolls back together with them. The
    /// caller removes the recording's `events.ahr` (and drops its cached
    /// writer) inside that transaction, so a crash before the commit leaves
    /// the re-import's placeholder values, and the next registration repeats
    /// the re-import.
    pub async fn truncate_on(
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            r#"
            UPDATE recordings_index
            SET acknowledged_seq = 0,
                finalized = 0,
                final_event_seq = NULL,
                finalized_at = NULL
            WHERE session_id = ?
            "#,
        );
        sqlx::query(&sql).bind(session_id).execute(&mut *conn).await?;
        Ok(())
    }

    /// Reopen a finalized recording for further appends, keeping its
    /// high-water-mark (Fleet-Session-Archive.md §3, "The key": an imported
    /// session whose native file grew appends its new events, and finalizing
    /// again re-indexes it). Only the import registration calls this; live
    /// sessions keep the one-way finalize. A no-op on an open recording or a
    /// missing row.
    pub async fn reopen(&self, session_id: &str) -> crate::Result<()> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE recordings_index
            SET finalized = 0,
                final_event_seq = NULL,
                finalized_at = NULL
            WHERE session_id = ? AND finalized <> 0
            "#,
        )
        .await?;
        sqlx::query(&sql).bind(session_id).execute(self.pool).await?;
        Ok(())
    }
}

/// The statement of [`TaskLaunchParamsStore::get_by_session`], with `?`
/// placeholders (session id, then organization). Every session read runs it,
/// so it must be an index search, never a scan of the table and its launch
/// prompts: `idx_task_launch_params_session` (migration
/// `20261118000200_task_launch_params_session_index`) serves the `session_id` term,
/// since the `CAST` of `org_id` defeats the `(org_id, session_id)` index.
/// Public so the query-plan test (`tests/session_lookup_plans.rs`) explains
/// exactly this statement.
pub const TASK_LAUNCH_PARAMS_BY_SESSION_SQL: &str = r#"
            SELECT id, session_id, prompt, repo_url, branch, "commit", delivery, instances, labels, browser_automation, browser_profile, chatgpt_username, codex_workspace
            FROM task_launch_params WHERE session_id = ? AND CAST(org_id AS TEXT) = ?
            "#;

/// Insert one launch-parameters row for `org_id` on `conn` (inside the
/// caller's tenant transaction). Shared by [`TaskLaunchParamsStore::insert`]
/// and [`SessionStore::insert_with_launch_params`].
async fn insert_launch_params_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    record: &TaskLaunchParamsRecord,
) -> crate::Result<i64> {
    let tenant_id_expression = if crate::db_time::conn_is_postgres(conn) {
        "CAST(? AS UUID)"
    } else {
        "?"
    };
    let template = format!(
        r#"
        INSERT INTO task_launch_params (org_id, session_id, prompt, repo_url, branch, "commit", delivery, instances, labels, browser_automation, browser_profile, chatgpt_username, codex_workspace)
        VALUES ({tenant_id_expression}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id
        "#
    );
    let sql = portable_conn(conn, &template);
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(&record.session_id)
        .bind(&record.prompt)
        .bind(&record.repo_url)
        .bind(&record.branch)
        .bind(&record.commit)
        .bind(&record.delivery)
        .bind(record.instances)
        .bind(&record.labels)
        .bind(record.browser_automation)
        .bind(&record.browser_profile)
        .bind(&record.chatgpt_username)
        .bind(&record.codex_workspace)
        .fetch_one(&mut *conn)
        .await?;
    Ok(row.try_get(0)?)
}

/// Database operations for task launch parameters (legacy).
pub struct TaskLaunchParamsStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> TaskLaunchParamsStore<'a> {
    /// Create a new TaskLaunchParamsStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            database: None,
            tenant,
        }
    }

    pub fn for_database(
        database: &'a crate::Database,
        tenant: &'a crate::tenant::TenantContext,
    ) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            tenant,
        }
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        if let Some(database) = self.database {
            database.begin_tenant_tx(self.tenant.org_id().as_str()).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    /// Insert a new task launch parameters record.
    ///
    /// The record is automatically assigned to the tenant from the TenantContext.
    pub async fn insert(&self, record: &TaskLaunchParamsRecord) -> crate::Result<i64> {
        let mut tx = self.begin_operation().await?;
        let id = self.insert_on(tx.as_mut(), record).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// [`Self::insert`] on a caller-owned connection, normally the org's signed
    /// transaction, so the launch parameters commit together with the session
    /// they belong to (see [`SessionStore::insert_on`]).
    pub async fn insert_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        record: &TaskLaunchParamsRecord,
    ) -> crate::Result<i64> {
        insert_launch_params_on(conn, self.tenant.org_id().as_str(), record).await
    }

    /// Get task launch parameters by session ID.
    ///
    /// Only returns parameters if they belong to the current tenant.
    pub async fn get_by_session(
        &self,
        session_id: &str,
    ) -> crate::Result<Option<TaskLaunchParamsRecord>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(tx.as_mut(), TASK_LAUNCH_PARAMS_BY_SESSION_SQL);
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?;
        let record = row.as_ref().map(Self::map_row).transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    /// Get task launch parameters for many session IDs in one tenant-scoped query.
    ///
    /// Session list endpoints often reconstruct dozens or thousands of sessions at
    /// once. Fetching launch params one session at a time turns those endpoints
    /// into an avoidable N+1 query pattern, which is especially visible in the
    /// live monitoring UI.
    pub async fn list_by_sessions(
        &self,
        session_ids: &[String],
    ) -> crate::Result<HashMap<String, TaskLaunchParamsRecord>> {
        const CHUNK_SIZE: usize = 500;

        let mut tx = self.begin_operation().await?;
        let mut records = HashMap::new();
        for chunk in session_ids.chunks(CHUNK_SIZE) {
            if chunk.is_empty() {
                continue;
            }

            let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(", ");
            let sql = format!(
                r#"
                SELECT id, session_id, prompt, repo_url, branch, "commit", delivery, instances, labels, browser_automation, browser_profile, chatgpt_username, codex_workspace
                FROM task_launch_params
                WHERE CAST(org_id AS TEXT) = ? AND session_id IN ({placeholders})
                "#
            );
            let sql = portable_conn(tx.as_mut(), &sql);
            let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
            for session_id in chunk {
                query = query.bind(session_id);
            }

            let rows = query.fetch_all(tx.as_mut()).await?;
            for row in rows {
                let record = Self::map_row(&row)?;
                records.insert(record.session_id.clone(), record);
            }
        }

        tx.commit().await?;
        Ok(records)
    }

    /// Replace the labels recorded with `session_id`'s launch parameters (a
    /// JSON object of string values, as [`Self::insert`] records them).
    ///
    /// The launch parameters are the durable copy of a session's labels that
    /// every replica — and this one after a restart — reads a session's
    /// labels from; a label the server writes after launch (a session's
    /// validated `sdk.result`, its failure reason) is durable only once it is
    /// written here. Returns how many rows changed (0 when the session has no
    /// launch parameters in this tenant).
    pub async fn set_labels(&self, session_id: &str, labels: &str) -> crate::Result<u64> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE task_launch_params SET labels = ? WHERE session_id = ? \
             AND CAST(org_id AS TEXT) = ?",
        );
        let updated = sqlx::query(&sql)
            .bind(labels)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(updated)
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<TaskLaunchParamsRecord> {
        Ok(TaskLaunchParamsRecord {
            id: row.try_get(0)?,
            session_id: row.try_get(1)?,
            prompt: row.try_get(2)?,
            repo_url: row.try_get(3)?,
            branch: row.try_get(4)?,
            commit: row.try_get(5)?,
            delivery: row.try_get(6)?,
            instances: row.try_get(7)?,
            labels: row.try_get(8)?,
            browser_automation: row.try_get(9)?,
            browser_profile: row.try_get(10)?,
            chatgpt_username: row.try_get(11)?,
            codex_workspace: row.try_get(12)?,
        })
    }
}

/// Database operations for filesystem snapshots (the REST session timeline's
/// snapshot metadata).
///
/// Every operation runs in its own tenant transaction opened by
/// [`crate::Database::begin_tenant_tx`] for the context's org. On hosted
/// PostgreSQL that transaction carries the signed org context, so the forced
/// `ah_tenant_isolation` policy on `fs_snapshots` binds each statement to that
/// org in the database, not only in the `WHERE` clause. Local SQLite gets an
/// ordinary transaction. Each operation is a single statement, so a write is
/// always the transaction's first statement.
pub struct FsSnapshotStore<'a> {
    database: &'a crate::Database,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> FsSnapshotStore<'a> {
    /// Create a new FsSnapshotStore over the given database and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(database: &'a crate::Database, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { database, tenant }
    }

    /// Keep `AnyRow` decoding backend-neutral. sqlx's `Any` driver cannot
    /// decode PostgreSQL TIMESTAMPTZ or JSONB, so PostgreSQL renders `ts` as
    /// an ISO-8601 microsecond UTC string (the column's full precision) and
    /// `metadata` as its JSON text.
    fn row_projection(is_postgres: bool) -> &'static str {
        if is_postgres {
            "id, session_id, \
             to_char(ts AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS ts, \
             provider, ref, path, parent_id, CAST(metadata AS TEXT) AS metadata"
        } else {
            "id, session_id, ts, provider, ref, path, parent_id, metadata"
        }
    }

    /// Insert a new filesystem snapshot record.
    ///
    /// The snapshot is automatically assigned to the tenant from the
    /// TenantContext. On PostgreSQL `ts` must be a timestamp PostgreSQL can
    /// parse and `metadata`, when present, valid JSON (the columns are
    /// TIMESTAMPTZ and JSONB); SQLite stores both as given.
    pub async fn insert(&self, record: &FsSnapshotRecord) -> crate::Result<i64> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let (org_id, ts, metadata) = if crate::db_time::conn_is_postgres(transaction.as_mut()) {
            (
                "CAST(? AS UUID)",
                "CAST(? AS TIMESTAMPTZ)",
                "CAST(? AS JSONB)",
            )
        } else {
            ("?", "?", "?")
        };
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            INSERT INTO fs_snapshots (org_id, session_id, ts, provider, ref, path, parent_id, metadata)
            VALUES ({org_id}, ?, {ts}, ?, ?, ?, ?, {metadata}) RETURNING id
            "#
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&record.session_id)
            .bind(&record.ts)
            .bind(&record.provider)
            .bind(&record.ref_)
            .bind(&record.path)
            .bind(record.parent_id)
            .bind(&record.metadata)
            .fetch_one(transaction.as_mut())
            .await?;
        let id: i64 = row.try_get(0)?;
        // The RETURNING row has been read in full; commit before another
        // pooled connection can look the id up.
        transaction.commit().await?;
        Ok(id)
    }

    /// List filesystem snapshots by session ID.
    ///
    /// Only returns snapshots that belong to the current tenant.
    pub async fn list_by_session(&self, session_id: &str) -> crate::Result<Vec<FsSnapshotRecord>> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let is_postgres = crate::db_time::conn_is_postgres(transaction.as_mut());
        let projection = Self::row_projection(is_postgres);
        let org_id = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        // Order by the stored column, not the PostgreSQL text projection that
        // carries the same name.
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            SELECT {projection}
            FROM fs_snapshots
            WHERE session_id = ? AND org_id = {org_id}
            ORDER BY fs_snapshots.ts ASC
            "#
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(transaction.as_mut())
            .await?;
        transaction.commit().await?;

        let mut snapshots = Vec::new();
        for row in rows {
            snapshots.push(Self::map_row(&row)?);
        }
        Ok(snapshots)
    }

    /// The earliest record of the current tenant whose `provider` and `ref`
    /// are these, if any.
    ///
    /// A hosted session's snapshot is held by its executor; its record here is
    /// the registry entry that says so, and the snapshot routes find it by the
    /// snapshot id (`ref`). Another organization's record is invisible: the
    /// statement runs in the tenant's signed transaction and names its
    /// organization.
    pub async fn find_by_ref(
        &self,
        provider: &str,
        ref_: &str,
    ) -> crate::Result<Option<FsSnapshotRecord>> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let is_postgres = crate::db_time::conn_is_postgres(transaction.as_mut());
        let projection = Self::row_projection(is_postgres);
        let org_id = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            SELECT {projection}
            FROM fs_snapshots
            WHERE provider = ? AND ref = ? AND org_id = {org_id}
            ORDER BY fs_snapshots.ts ASC, fs_snapshots.id ASC
            LIMIT 1
            "#
            ),
        );
        let row = sqlx::query(&sql)
            .bind(provider)
            .bind(ref_)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(transaction.as_mut())
            .await?;
        transaction.commit().await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    /// The sessions of the current tenant with a record whose `ref` is this,
    /// whatever its provider.
    pub async fn sessions_of_ref(&self, ref_: &str) -> crate::Result<Vec<String>> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let org_id = if crate::db_time::conn_is_postgres(transaction.as_mut()) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                "SELECT DISTINCT session_id FROM fs_snapshots WHERE ref = ? AND org_id = {org_id}"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(ref_)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(transaction.as_mut())
            .await?;
        transaction.commit().await?;
        rows.iter()
            .map(|row| Ok(sqlx::Row::try_get::<String, _>(row, "session_id")?))
            .collect()
    }

    /// Every record of the current tenant whose `provider` is this, oldest
    /// first (a hosted deployment's registry of the snapshots its executors
    /// hold, for `GET /api/v1/snapshots`).
    pub async fn list_by_provider(&self, provider: &str) -> crate::Result<Vec<FsSnapshotRecord>> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let is_postgres = crate::db_time::conn_is_postgres(transaction.as_mut());
        let projection = Self::row_projection(is_postgres);
        let org_id = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            SELECT {projection}
            FROM fs_snapshots
            WHERE provider = ? AND org_id = {org_id}
            ORDER BY fs_snapshots.ts ASC, fs_snapshots.id ASC
            "#
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(provider)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(transaction.as_mut())
            .await?;
        transaction.commit().await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// Delete every record of the current tenant whose `provider` and `ref`
    /// are these, returning how many there were: the registry entry of a
    /// snapshot its executor deleted. Another organization's records are
    /// untouched: the statement runs in the tenant's signed transaction and
    /// names its organization, under the forced tenant floor.
    pub async fn delete_by_ref(&self, provider: &str, ref_: &str) -> crate::Result<u64> {
        let mut transaction = self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await?;
        let org_id = if crate::db_time::conn_is_postgres(transaction.as_mut()) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                "DELETE FROM fs_snapshots WHERE provider = ? AND ref = ? AND org_id = {org_id}"
            ),
        );
        let deleted = sqlx::query(&sql)
            .bind(provider)
            .bind(ref_)
            .bind(self.tenant.org_id().as_str())
            .execute(transaction.as_mut())
            .await?
            .rows_affected();
        transaction.commit().await?;
        Ok(deleted)
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<FsSnapshotRecord> {
        Ok(FsSnapshotRecord {
            id: row.try_get(0)?,
            session_id: row.try_get(1)?,
            ts: row.try_get(2)?,
            provider: row.try_get(3)?,
            ref_: row.try_get(4)?,
            path: row.try_get(5)?,
            parent_id: row.try_get(6)?,
            metadata: row.try_get(7)?,
        })
    }
}

/// Database operations for key-value store.
pub struct KvStore<'a> {
    pool: &'a AnyPool,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> KvStore<'a> {
    /// Create a new KvStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { pool, tenant }
    }

    /// Set a key-value pair within a scope.
    ///
    /// All keys are automatically scoped to the current tenant.
    pub async fn set(&self, scope: &str, key: &str, value: Option<&str>) -> crate::Result<()> {
        sqlx::query(
            r#"
            INSERT OR REPLACE INTO kv (org_id, scope, k, v)
            VALUES (?, ?, ?, ?)
            "#,
        )
        .bind(self.tenant.org_id().as_str())
        .bind(scope)
        .bind(key)
        .bind(value)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Get a value by scope and key.
    ///
    /// Only returns values that belong to the current tenant.
    pub async fn get(&self, scope: &str, key: &str) -> crate::Result<Option<String>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT v FROM kv WHERE scope = ? AND k = ? AND org_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(scope)
            .bind(key)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(self.pool)
            .await?;

        match row {
            Some(row) => Ok(row.try_get(0)?),
            None => Ok(None),
        }
    }
}

/// Database operations for drafts.
pub struct DraftStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    tenant: &'a crate::tenant::TenantContext,
    /// Active team sub-scope (Org-Team OT4). An active team sees its own rows
    /// plus org-level rows; org-level access sees every row in the org.
    team: Option<crate::tenant::TeamId>,
}

impl<'a> DraftStore<'a> {
    /// Create a new DraftStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            database: None,
            tenant,
            team: None,
        }
    }

    /// Construct a request-scoped store from a typed database. Hosted
    /// PostgreSQL callers must use this constructor so every operation runs in
    /// the database's signed tenant transaction.
    pub fn for_database(
        database: &'a crate::Database,
        tenant: &'a crate::tenant::TenantContext,
    ) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            tenant,
            team: None,
        }
    }

    /// Refine this store to the active team selected for the request.
    pub fn with_team(mut self, team: Option<crate::tenant::TeamId>) -> Self {
        self.team = team;
        self
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        if let Some(database) = self.database {
            database.begin_tenant_tx(self.tenant.org_id().as_str()).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    async fn ensure_tenant_row_on(&self, conn: &mut sqlx::AnyConnection) -> crate::Result<()> {
        let id = self.tenant.org_id().as_str();
        let id_expression = if crate::db_time::conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let template = format!(
            "INSERT INTO orgs (id, name, slug, status) \
             VALUES ({id_expression}, ?, ?, 'active') ON CONFLICT(id) DO NOTHING"
        );
        let sql = portable_conn(conn, &template);
        sqlx::query(&sql)
            .bind(id)
            .bind(format!("Platform organization {id}"))
            .bind(format!("platform-{id}"))
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    fn team_clause(&self) -> &'static str {
        if self.team.is_some() {
            // sqlx::Any binds TeamId through its string representation. Cast
            // the PostgreSQL UUID catalog column before comparison, matching
            // the org predicate and keeping this query portable to SQLite.
            " AND (CAST(team_id AS TEXT) = ? OR team_id IS NULL)"
        } else {
            ""
        }
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<DraftRecord> {
        Ok(DraftRecord {
            id: row.try_get(0)?,
            description: row.try_get(1)?,
            repository: row.try_get(2)?,
            branch: row.try_get(3)?,
            models: row.try_get(4)?,
            created_at: row.try_get(5)?,
            updated_at: row.try_get(6)?,
            repository_id: row.try_get(7)?,
        })
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        id: &str,
        for_update: bool,
    ) -> crate::Result<Option<DraftRecord>> {
        let (created_at, updated_at, repository_id) = if crate::db_time::conn_is_postgres(conn) {
            (
                r#"to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#,
                r#"to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#,
                "CAST(NULL AS TEXT)",
            )
        } else {
            ("created_at", "updated_at", "repository_id")
        };
        let lock_clause = if for_update && crate::db_time::conn_is_postgres(conn) {
            " FOR UPDATE"
        } else {
            ""
        };
        let sql = portable_conn(
            conn,
            &format!(
                r#"
                SELECT id, description, repository, branch, models, {created_at}, {updated_at}, {repository_id}
                FROM drafts WHERE id = ? AND CAST(org_id AS TEXT) = ?{}{lock_clause}
                "#,
                self.team_clause()
            ),
        );
        let mut query = sqlx::query(&sql).bind(id).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        query.fetch_optional(&mut *conn).await?.as_ref().map(Self::map_row).transpose()
    }

    async fn update_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        record: &DraftRecord,
    ) -> crate::Result<u64> {
        let is_postgres = crate::db_time::conn_is_postgres(conn);
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        // The authoritative PostgreSQL catalog has never carried the
        // SQLite-only `drafts.repository_id` migration. Preserve the local
        // catalog link on SQLite, while keeping hosted PostgreSQL compatible
        // without serving-path DDL.
        let repository_id_assignment = if is_postgres {
            ""
        } else {
            ", repository_id = ?"
        };
        let sql = portable_conn(
            conn,
            &format!(
                r#"
                UPDATE drafts
                SET description = ?, repository = ?, branch = ?, models = ?, updated_at = {timestamp_expression}{repository_id_assignment}
                WHERE id = ? AND CAST(org_id AS TEXT) = ?{}
                "#,
                self.team_clause()
            ),
        );
        let mut query = sqlx::query(&sql)
            .bind(&record.description)
            .bind(&record.repository)
            .bind(&record.branch)
            .bind(&record.models)
            .bind(&record.updated_at);
        if !is_postgres {
            query = query.bind(&record.repository_id);
        }
        query = query.bind(&record.id).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        Ok(query.execute(&mut *conn).await?.rows_affected())
    }

    /// Insert a new draft record.
    ///
    /// The draft is automatically assigned to the tenant from the TenantContext.
    pub async fn insert(&self, record: &DraftRecord) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        self.ensure_tenant_row_on(tx.as_mut()).await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let repository_id_column = if is_postgres { "" } else { ", repository_id" };
        let repository_id_value = if is_postgres { "" } else { ", ?" };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
                INSERT INTO drafts (org_id, team_id, id, description, repository, branch, models, created_at, updated_at{repository_id_column})
                VALUES ({org_expression}, ?, ?, ?, ?, ?, ?, {timestamp_expression}, {timestamp_expression}{repository_id_value})
                "#
            ),
        );
        let mut query = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(self.team.as_ref().map(|team| team.as_str()))
            .bind(&record.id)
            .bind(&record.description)
            .bind(&record.repository)
            .bind(&record.branch)
            .bind(&record.models)
            .bind(&record.created_at)
            .bind(&record.updated_at);
        if !is_postgres {
            query = query.bind(&record.repository_id);
        }
        query.execute(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Get a draft by its ID.
    ///
    /// Only returns the draft if it belongs to the current tenant.
    pub async fn get_by_id(&self, id: &str) -> crate::Result<Option<DraftRecord>> {
        let mut tx = self.begin_operation().await?;
        let record = self.get_on(tx.as_mut(), id, false).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// List all drafts for the current tenant.
    pub async fn list(&self) -> crate::Result<Vec<DraftRecord>> {
        let mut tx = self.begin_operation().await?;
        let (created_at, updated_at, repository_id) =
            if crate::db_time::conn_is_postgres(tx.as_mut()) {
                (
                    r#"to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#,
                    r#"to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')"#,
                    "CAST(NULL AS TEXT)",
                )
            } else {
                ("created_at", "updated_at", "repository_id")
            };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
                SELECT id, description, repository, branch, models, {created_at}, {updated_at}, {repository_id}
                FROM drafts WHERE CAST(org_id AS TEXT) = ?{} ORDER BY updated_at DESC
                "#,
                self.team_clause()
            ),
        );
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let rows = query.fetch_all(tx.as_mut()).await?;
        let drafts = rows.iter().map(Self::map_row).collect::<crate::Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(drafts)
    }

    /// Update a draft.
    ///
    /// Only updates the draft if it belongs to the current tenant.
    pub async fn update(&self, record: &DraftRecord) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let affected = self.update_on(tx.as_mut(), record).await?;
        if affected != 1 {
            return Err(crate::Error::generic(format!(
                "draft update affected {affected} rows for id {}",
                record.id
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Atomically read, transform, and update a visible draft. Returns `None`
    /// when the id is absent or hidden by org/team scope.
    pub async fn update_with<F>(&self, id: &str, update: F) -> crate::Result<Option<DraftRecord>>
    where
        F: FnOnce(DraftRecord) -> crate::Result<DraftRecord>,
    {
        let mut tx = self.begin_operation().await?;
        let Some(current) = self.get_on(tx.as_mut(), id, true).await? else {
            tx.commit().await?;
            return Ok(None);
        };
        let updated = update(current)?;
        let affected = self.update_on(tx.as_mut(), &updated).await?;
        if affected != 1 {
            return Err(crate::Error::generic(format!(
                "draft update affected {affected} rows for id {id}"
            )));
        }
        let persisted = self.get_on(tx.as_mut(), id, false).await?.ok_or_else(|| {
            crate::Error::generic(format!("updated draft {id} could not be reloaded"))
        })?;
        tx.commit().await?;
        Ok(Some(persisted))
    }

    /// Delete a draft by its ID.
    ///
    /// Only deletes the draft if it belongs to the current tenant.
    pub async fn delete(&self, id: &str) -> crate::Result<()> {
        self.delete_existing(id).await?;
        Ok(())
    }

    /// Delete a visible draft, reporting whether exactly one row was removed.
    pub async fn delete_existing(&self, id: &str) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "DELETE FROM drafts WHERE id = ? AND CAST(org_id AS TEXT) = ?{}",
                self.team_clause()
            ),
        );
        let mut query = sqlx::query(&sql).bind(id).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str());
        }
        let affected = query.execute(tx.as_mut()).await?.rows_affected();
        if affected > 1 {
            return Err(crate::Error::generic(format!(
                "draft delete affected {affected} rows for id {id}"
            )));
        }
        tx.commit().await?;
        Ok(affected == 1)
    }
}

// =============================================================================
// Feedback Request Types
// =============================================================================

/// Type of feedback request.
///
/// Determines the expected format of the response and how the UI should render
/// the feedback request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedbackType {
    /// Open-ended question requiring a text response.
    Question,
    /// Multiple choice selection from provided options.
    Options,
    /// Yes/no confirmation request.
    Confirmation,
    /// Informational message, no response expected.
    Information,
    /// Agent-provided rich form hosted from the feedback content directory.
    #[serde(rename = "custom_form", alias = "customform")]
    CustomForm,
}

impl std::fmt::Display for FeedbackType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeedbackType::Question => write!(f, "question"),
            FeedbackType::Options => write!(f, "options"),
            FeedbackType::Confirmation => write!(f, "confirmation"),
            FeedbackType::Information => write!(f, "information"),
            FeedbackType::CustomForm => write!(f, "custom_form"),
        }
    }
}

impl FromStr for FeedbackType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "question" => Ok(FeedbackType::Question),
            "options" => Ok(FeedbackType::Options),
            "confirmation" => Ok(FeedbackType::Confirmation),
            "information" => Ok(FeedbackType::Information),
            "custom_form" | "customform" => Ok(FeedbackType::CustomForm),
            _ => Err(format!("Unknown feedback type: {}", s)),
        }
    }
}

/// Status of a feedback request in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedbackStatus {
    /// Feedback request is pending user response.
    Pending,
    /// User has provided a response.
    Answered,
    /// Feedback request has expired without response.
    Expired,
    /// Agent has withdrawn the feedback request.
    Withdrawn,
}

impl std::fmt::Display for FeedbackStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeedbackStatus::Pending => write!(f, "pending"),
            FeedbackStatus::Answered => write!(f, "answered"),
            FeedbackStatus::Expired => write!(f, "expired"),
            FeedbackStatus::Withdrawn => write!(f, "withdrawn"),
        }
    }
}

impl FromStr for FeedbackStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "pending" => Ok(FeedbackStatus::Pending),
            "answered" => Ok(FeedbackStatus::Answered),
            "expired" => Ok(FeedbackStatus::Expired),
            "withdrawn" => Ok(FeedbackStatus::Withdrawn),
            _ => Err(format!("Unknown feedback status: {}", s)),
        }
    }
}

/// Unique identifier for a feedback request in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FeedbackRequestId(pub i64);

impl std::fmt::Display for FeedbackRequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Database model for feedback requests.
///
/// A FeedbackRequestRecord represents a request for human feedback during
/// task execution. Feedback requests may include rich HTML content served
/// from a content directory. Feedback is task-centric - it belongs to tasks,
/// not sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackRequestRecord {
    /// Unique identifier for this feedback request
    pub id: FeedbackRequestId,
    /// Task ID that this feedback belongs to (required - feedback is task-centric)
    pub task_id: String,
    /// Type of feedback requested
    pub feedback_type: FeedbackType,
    /// The question or message to present to the user
    pub question: String,
    /// JSON array of options (for FeedbackType::Options)
    pub options: Option<serde_json::Value>,
    /// JSON array of rich feedback attachments.
    pub attachments: Option<serde_json::Value>,
    /// Agent-supplied structured context.
    pub context: Option<serde_json::Value>,
    /// Optional session ID that created the request.
    pub session_id: Option<String>,
    /// Path to directory containing HTML content (relative to .ah/feedback/)
    pub content_dir: Option<String>,
    /// Human-friendly timeout metadata supplied by the agent.
    pub timeout: Option<String>,
    /// Current status of this feedback request
    pub status: FeedbackStatus,
    /// Durable Manager-answer delivery operation, while one exists. The
    /// request remains Pending until that operation is acknowledged and
    /// finalized atomically.
    pub delivery_operation_id: Option<String>,
    /// Current state of the durable Manager-answer delivery operation.
    pub delivery_operation_state: Option<String>,
    /// User's response (JSON value)
    pub response: Option<serde_json::Value>,
    /// Optional user comment submitted with the response.
    pub response_comment: Option<String>,
    /// Timestamp when this request was created (ISO 8601 format)
    pub created_at: String,
    /// Timestamp when this request was last updated (ISO 8601 format)
    pub updated_at: String,
    /// Optional expiration timestamp (ISO 8601 format)
    pub expires_at: Option<String>,
    /// The authenticated platform user that answered this request. `None` until
    /// answered, and for Manager-resolved / expired / withdrawn requests that no
    /// human answered. Platform-Analytics PM0 attributes human-response latency
    /// to the RESPONDER via this column (not the task owner).
    pub responder_user_id: Option<String>,
    /// When the request was answered (ISO 8601). Set by the transition to
    /// `answered` and never afterwards, so — unlike `updated_at`, which
    /// delivery bookkeeping rewrites — it says when the answer was given.
    /// `None` until answered.
    pub answered_at: Option<String>,
    /// The channel the request is delivered on: the JSON `ChannelOrigin` its
    /// task arrived on, copied when the request was created. `None` only on
    /// requests created before origins were recorded.
    pub origin: Option<serde_json::Value>,
    /// The JSON `FeedbackChannelDelivery` describing how the request was
    /// delivered on its origin channel and whether that was retracted.
    pub channel_delivery: Option<serde_json::Value>,
    /// The JSON `RelayedFeedback` this request mirrors, when it was raised on
    /// another Agent Harbor server that runs this task after a provider-native
    /// hand-off and relayed here for delivery on the task's origin channel.
    /// `None` for every request raised on this server.
    pub relayed_from: Option<serde_json::Value>,
    /// The JSON `FeedbackExploration`: the candidate answers being explored
    /// speculatively while the request is pending, the session exploring each,
    /// and what the answer did to them. `None` when nothing is explored.
    pub exploration: Option<serde_json::Value>,
    /// The JSON array of related questions an `options` request asks together
    /// (`specs/Agent-Feedback.md` § "Related options"). `None` on every other
    /// request.
    pub questions: Option<serde_json::Value>,
    /// The JSON `FeedbackReframes`: the waiting item a Manager's reframed
    /// question stands in for, as the request's creator sent it
    /// (`specs/Manager-Agent.md` § A sub-agent's question, FM-REQ55). `None`
    /// on every request that reframes nothing. Written once, at creation.
    pub reframes: Option<serde_json::Value>,
    /// The request's free-form tags (`specs/Agent-Feedback.md` § Tags,
    /// AFB-REQ8), as the server normalized them; empty on a request that has
    /// none, which is every request created before tags existed. Agents change
    /// them at any time ([`FeedbackRequestStore::update_tags`]).
    #[serde(default)]
    pub tags: Vec<String>,
}

/// What [`FeedbackRequestStore::update_tags`] did.
#[derive(Debug, Clone)]
pub enum FeedbackTagsUpdate {
    /// The tenant has no such request.
    NotFound,
    /// The change was refused (the reason, as the caller's `apply` gave it);
    /// nothing was written.
    Refused(String),
    /// The request after the change; `changed` is `false` when its tags were
    /// already those, and nothing was written.
    Updated {
        record: Box<FeedbackRequestRecord>,
        changed: bool,
    },
}

impl FeedbackRequestRecord {
    /// The channel id of [`Self::origin`], when one is recorded.
    pub fn origin_channel(&self) -> Option<&str> {
        self.origin.as_ref()?.get("channel")?.as_str()
    }

    /// Check if the feedback request is in a terminal state
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.status,
            FeedbackStatus::Answered | FeedbackStatus::Expired | FeedbackStatus::Withdrawn
        )
    }

    /// Check if the feedback request is still pending
    pub fn is_pending(&self) -> bool {
        matches!(self.status, FeedbackStatus::Pending)
    }
}

/// Parameters for creating a new feedback request.
#[derive(Debug, Clone)]
pub struct CreateFeedbackRequestParams {
    /// Task ID that this feedback belongs to (required - feedback is task-centric)
    pub task_id: String,
    /// Type of feedback requested
    pub feedback_type: FeedbackType,
    /// The question or message to present to the user
    pub question: String,
    /// Options for multiple choice (FeedbackType::Options)
    pub options: Option<serde_json::Value>,
    /// Related questions of an options request, instead of `options`
    /// (`specs/Agent-Feedback.md` § "Related options").
    pub questions: Option<serde_json::Value>,
    /// Rich media or links attached to the feedback request.
    pub attachments: Option<serde_json::Value>,
    /// Agent-supplied structured context.
    pub context: Option<serde_json::Value>,
    /// Optional session ID that created this request.
    pub session_id: Option<String>,
    /// Path to directory containing HTML content
    pub content_dir: Option<String>,
    /// Human-friendly timeout metadata supplied by the agent.
    pub timeout: Option<String>,
    /// Optional expiration timestamp
    pub expires_at: Option<String>,
    /// The JSON `ChannelOrigin` the request is delivered on. The REST handler
    /// refuses to create a request without one; it is optional here only so
    /// the store can be exercised directly.
    pub origin: Option<serde_json::Value>,
}

/// Parameters for updating a feedback request.
#[derive(Debug, Clone, Default)]
pub struct UpdateFeedbackRequestParams {
    /// New status
    pub status: Option<FeedbackStatus>,
    /// User's response
    pub response: Option<serde_json::Value>,
    /// Optional user comment submitted with the response.
    pub response_comment: Option<String>,
    /// The platform user answering the request. `None` leaves the stored value
    /// unchanged (so non-response transitions — expiry/withdrawal — never stamp a
    /// responder). Set on a human `respond()` to attribute the response latency.
    pub responder_user_id: Option<String>,
}

/// Filter options for listing feedback requests.
#[derive(Debug, Clone, Default)]
pub struct FeedbackRequestFilter {
    /// Filter by the channel the request is delivered on (its origin).
    pub origin_channel: Option<String>,
    /// Filter by task ID
    pub task_id: Option<String>,
    /// Filter by status
    pub status: Option<FeedbackStatus>,
    /// Filter by feedback type
    pub feedback_type: Option<FeedbackType>,
    /// Filter by session ID
    pub session_id: Option<String>,
    /// Only the requests whose `reframes` names this inbox item: the
    /// Manager's reframed questions of it (`specs/Manager-Agent.md`
    /// FM-REQ55).
    pub reframes_item_id: Option<String>,
    /// Only the requests carrying this tag, compared ignoring case (Unicode
    /// lower case, as the tags' own duplicates are; `specs/Agent-Feedback.md`
    /// § Tags). Applied after the query, before `limit` and `offset`, so a
    /// limited read still counts in the tagged requests.
    pub tag: Option<String>,
    /// Maximum number of results to return
    pub limit: Option<i64>,
    /// Number of results to skip (for pagination)
    pub offset: Option<i64>,
    /// The order the results come in, which `limit` and `offset` count in.
    pub order: FeedbackRequestOrder,
}

/// The order [`FeedbackRequestStore::list`] returns feedback requests in.
///
/// The order is applied by the query, before `LIMIT`, so a limited read keeps
/// the first rows of this order rather than an arbitrary subset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FeedbackRequestOrder {
    /// Newest created first (`created_at DESC, id DESC`).
    #[default]
    NewestCreated,
    /// Most recently answered first. A request from before `answered_at` was
    /// recorded falls back to its `updated_at`; a request with neither time
    /// comes last. Ties go to the newer id.
    NewestAnswered,
}

/// Which state a feedback request's channel delivery must be in for a
/// conditional delivery write to apply (`feedback_requests.delivery_state`).
///
/// Delivery on the origin channel is a small state machine -- `pending` (not
/// attempted), `in_flight` (claimed until a lease, the send may have begun),
/// `done` (the outcome is recorded) -- so that a request whose server died
/// before delivering it is found and delivered by a sweep, and so that two
/// deliverers (the creating handler and a sweep, or two sweeps) can never both
/// send it. Every transition is a compare-and-set on this precondition.
///
/// `in_flight` covers every side effect on the channel, not only the first
/// send: a request withdrawn while its delivery may be on a third-party
/// channel stays (or is put back) `in_flight` until its retraction is
/// recorded, so the retraction is claimed, survives a crash and is finished
/// by whoever settles the claim (see
/// [`FeedbackRequestStore::record_channel_delivery`] and
/// [`FeedbackRequestStore::withdraw_with_channel_delivery`]).
///
/// `delivery_lease_until` on a `pending` row is a retry time: a sweep that
/// could not plan the delivery (the channel store was unreachable) defers it
/// ([`FeedbackRequestStore::defer_channel_delivery`]) and the backlog skips
/// it until then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackDeliveryPrecondition {
    /// Nothing was attempted (`pending`) and the request is still pending.
    Unclaimed,
    /// The caller holds this claim: `in_flight` with exactly this lease, as
    /// returned by [`FeedbackRequestStore::claim_channel_delivery`].
    Claimed(String),
    /// A claim whose lease expired in database time: its deliverer stopped
    /// (or hung) somewhere between claiming and recording the outcome.
    ClaimExpired,
}

/// The lease an owed retraction is armed with when no deliverer holds it: the
/// epoch, already expired, so the next [`FeedbackDeliveryPrecondition::ClaimExpired`]
/// claim takes it. The same convention as the
/// `20261010000002_feedback_delivery_state` backfill of interrupted sends.
const OWED_RETRACTION_LEASE: &str = "1970-01-01T00:00:00.000Z";

/// Where a settled channel delivery goes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliverySettlement {
    /// Final: `done`.
    Done,
    /// `done`, written only while the request is not withdrawn.
    DoneUnlessWithdrawn,
    /// `done`, unless the request was withdrawn meanwhile; then the
    /// delivery that just reached the channel is owed a retraction and stays
    /// `in_flight` under the same lease.
    RetractIfWithdrawn,
}

/// Whether a recorded `FeedbackChannelDelivery` may be on the channel right
/// now and so needs retracting when its request is withdrawn: it was
/// delivered (`"state": "delivered"`), or its send was interrupted with an
/// unknown outcome (`"state": "failed"` with `"outcomeUnknown": true`), which
/// a withdrawal notice retracts. Read from the JSON, as the store records it,
/// so no caller can forget to say so. [`owed_retraction_sql`] is the same
/// predicate in SQL.
fn channel_delivery_owes_retraction(delivery: &serde_json::Value) -> bool {
    match delivery.get("state").and_then(serde_json::Value::as_str) {
        Some("delivered") => true,
        Some("failed") => {
            delivery.get("outcomeUnknown").and_then(serde_json::Value::as_bool) == Some(true)
        }
        _ => false,
    }
}

/// [`channel_delivery_owes_retraction`] as a SQL predicate on the
/// `channel_delivery` column of `feedback_requests` (JSONB on PostgreSQL,
/// JSON text on SQLite, where `json_extract` reads a JSON `true` as `1`).
fn owed_retraction_sql(is_postgres: bool) -> &'static str {
    if is_postgres {
        "(channel_delivery ->> 'state' = 'delivered' \
          OR (channel_delivery ->> 'state' = 'failed' \
              AND channel_delivery ->> 'outcomeUnknown' = 'true'))"
    } else {
        "(json_extract(channel_delivery, '$.state') = 'delivered' \
          OR (json_extract(channel_delivery, '$.state') = 'failed' \
              AND json_extract(channel_delivery, '$.outcomeUnknown') = 1))"
    }
}

/// What a withdrawal records about the request's channel delivery (see
/// [`FeedbackRequestStore::withdraw_with_channel_delivery`] and
/// [`FeedbackRequestStore::withdraw_with_retraction_retry`]).
#[derive(Debug, Clone, Copy)]
enum WithdrawalDelivery<'a> {
    /// The caller retracted nothing; a delivery that may be on the channel
    /// is re-armed as an owed retraction.
    Unretracted,
    /// The delivery as the caller's retraction left it; final.
    Settled(&'a serde_json::Value),
    /// The caller's retraction failed transiently; recorded, and retried by
    /// a sweep after `retry_after_secs`.
    RetryRetraction {
        delivery: &'a serde_json::Value,
        retry_after_secs: i64,
    },
}

/// A request whose delivery a sweep must finish, across every tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackDeliveryBacklogItem {
    /// The tenant the request belongs to.
    pub org_id: String,
    /// The request.
    pub id: FeedbackRequestId,
    /// `true` for an expired `in_flight` claim -- an interrupted delivery whose
    /// outcome is unknown, or, on a withdrawn request, a retraction still
    /// owed -- `false` for a request never attempted.
    pub interrupted: bool,
}

// =============================================================================
// Feedback Request Store
// =============================================================================

/// Database operations for feedback requests.
///
/// Provides CRUD operations and query methods for FeedbackRequestRecord entities.
/// Feedback requests are used for asynchronous human feedback during loop execution.
pub struct FeedbackRequestStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> FeedbackRequestStore<'a> {
    /// Apply expired durable-delivery lease transitions before exposing an
    /// operation state through feedback projections.
    ///
    /// This makes read-only post-crash polling sufficient to expose a
    /// pre-send claim as retryable and a post-send claim as uncertain.  The
    /// latter must remain quarantined until explicit reconciliation.
    async fn recover_expired_delivery_leases(&self) -> crate::Result<()> {
        let store = match self.database {
            Some(database) => {
                crate::session_delivery_operations::SessionDeliveryStore::for_database(
                    database,
                    self.tenant.org_id().as_str(),
                )
            }
            None => crate::session_delivery_operations::SessionDeliveryStore::new(self.pool),
        };
        store.recover_stale_claims().await.map(|_| ()).map_err(|error| {
            crate::Error::generic(format!(
                "failed to recover expired feedback delivery leases: {error}"
            ))
        })
    }

    /// Keep `AnyRow` decoding backend-neutral. PostgreSQL exposes JSONB and
    /// TIMESTAMPTZ with backend-specific type metadata that sqlx's `Any`
    /// driver cannot decode into the strings used by the public record model.
    /// Casting at the projection boundary also keeps JSON parsing centralized
    /// in [`Self::map_row`].
    fn row_projection(is_postgres: bool) -> &'static str {
        if is_postgres {
            "CAST(id AS BIGINT) AS id, task_id, feedback_type, question, \
             CAST(options AS TEXT) AS options, \
             CAST(attachments AS TEXT) AS attachments, \
             CAST(context AS TEXT) AS context, \
             session_id, content_dir, timeout, status, \
             CAST(response AS TEXT) AS response, response_comment, \
             CAST(created_at AS TEXT) AS created_at, \
             CAST(updated_at AS TEXT) AS updated_at, \
             CAST(expires_at AS TEXT) AS expires_at, \
             responder_user_id, delivery_operation_id, \
             CAST(origin AS TEXT) AS origin, \
             CAST(channel_delivery AS TEXT) AS channel_delivery, \
             CAST(relayed_from AS TEXT) AS relayed_from, \
             CAST(exploration AS TEXT) AS exploration, \
             CAST(answered_at AS TEXT) AS answered_at, \
             CAST(questions AS TEXT) AS questions, \
             CAST(reframes AS TEXT) AS reframes, \
             CAST(tags AS TEXT) AS tags"
        } else {
            "id, task_id, feedback_type, question, options, attachments, context, \
             session_id, content_dir, timeout, status, response, response_comment, \
             created_at, updated_at, expires_at, responder_user_id, delivery_operation_id, \
             origin, channel_delivery, relayed_from, exploration, answered_at, questions, \
             reframes, tags"
        }
    }

    /// Create a new FeedbackRequestStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            database: None,
            tenant,
        }
    }

    /// Construct a request-scoped store whose PostgreSQL operations establish
    /// the signed transaction-local tenant context required by forced RLS.
    pub fn for_database(
        database: &'a crate::Database,
        tenant: &'a crate::tenant::TenantContext,
    ) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            tenant,
        }
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        if let Some(database) = self.database {
            database.begin_tenant_tx(self.tenant.org_id().as_str()).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        id: FeedbackRequestId,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        let is_postgres = crate::db_time::conn_is_postgres(conn);
        let projection = Self::row_projection(is_postgres);
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {projection}, \
                   (SELECT state FROM session_delivery_operations delivery \
                     WHERE delivery.operation_id = feedback_requests.delivery_operation_id) \
                     AS delivery_operation_state \
                 FROM feedback_requests WHERE id = ? AND org_id = {org_expression}"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    /// Create a new feedback request and return the created record.
    ///
    /// The feedback request is automatically assigned to the tenant from the TenantContext.
    pub async fn create(
        &self,
        params: &CreateFeedbackRequestParams,
    ) -> crate::Result<FeedbackRequestRecord> {
        self.create_with_relay(params, None, None, &[]).await
    }

    /// Create a request carrying `tags` (`specs/Agent-Feedback.md` § Tags),
    /// and, when `reframes` is given, a Manager's reframed question as
    /// [`Self::create_reframing`] creates it. The tags are written in the
    /// statement that creates the request, as given: the caller normalized
    /// them (`ah_rest_api_contract::normalize_feedback_tags`).
    pub async fn create_tagged(
        &self,
        params: &CreateFeedbackRequestParams,
        reframes: Option<&serde_json::Value>,
        tags: &[String],
    ) -> crate::Result<FeedbackRequestRecord> {
        self.create_with_relay(params, None, reframes, tags).await
    }

    /// Create a Manager's reframed question: a request that stands in for the
    /// waiting item `reframes` names (the JSON `FeedbackReframes` its creator
    /// sent; `specs/Manager-Agent.md` § A sub-agent's question, FM-REQ55).
    /// Written in the same statement as the request, so no reader ever sees
    /// the request without it.
    pub async fn create_reframing(
        &self,
        params: &CreateFeedbackRequestParams,
        reframes: &serde_json::Value,
    ) -> crate::Result<FeedbackRequestRecord> {
        self.create_with_relay(params, None, Some(reframes), &[]).await
    }

    /// Create a request that mirrors one raised on another Agent Harbor server
    /// (a provider-native hand-off target), recording which one.
    ///
    /// `relay_key` is the mirrored request's identity as one string; the
    /// `(org_id, relay_key)` unique index makes a second mirror of the same
    /// remote request fail rather than duplicate it, so a caller that loses a
    /// race reads the winner with [`Self::find_by_relay_key`]. `tags` are the
    /// remote request's, written as given: the caller cleaned them
    /// (`ah_rest_api_contract::sanitize_remote_tags`).
    pub async fn create_relayed(
        &self,
        params: &CreateFeedbackRequestParams,
        relayed_from: &serde_json::Value,
        relay_key: &str,
        tags: &[String],
    ) -> crate::Result<FeedbackRequestRecord> {
        self.create_with_relay(params, Some((relayed_from, relay_key)), None, tags)
            .await
    }

    /// The mirror of a relayed request, by its relay key.
    pub async fn find_by_relay_key(
        &self,
        relay_key: &str,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let projection = Self::row_projection(is_postgres);
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {projection}, \
                   (SELECT state FROM session_delivery_operations delivery \
                     WHERE delivery.operation_id = feedback_requests.delivery_operation_id) \
                     AS delivery_operation_state \
                 FROM feedback_requests WHERE relay_key = ? AND org_id = {org_expression}"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(relay_key)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?;
        let record = row.as_ref().map(Self::map_row).transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    async fn create_with_relay(
        &self,
        params: &CreateFeedbackRequestParams,
        relay: Option<(&serde_json::Value, &str)>,
        reframes: Option<&serde_json::Value>,
        tags: &[String],
    ) -> crate::Result<FeedbackRequestRecord> {
        let tags_json = serde_json::to_string(tags)?;
        let relayed_from_json = relay.map(|(value, _)| serde_json::to_string(value)).transpose()?;
        let reframes_json = reframes.map(serde_json::to_string).transpose()?;
        let relay_key = relay.map(|(_, key)| key.to_string());
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let options_json = params.options.as_ref().map(serde_json::to_string).transpose()?;
        let questions_json = params.questions.as_ref().map(serde_json::to_string).transpose()?;
        let attachments_json =
            params.attachments.as_ref().map(serde_json::to_string).transpose()?;
        let context_json = params.context.as_ref().map(serde_json::to_string).transpose()?;
        let origin_json = params.origin.as_ref().map(serde_json::to_string).transpose()?;
        let origin_channel = params
            .origin
            .as_ref()
            .and_then(|origin| origin.get("channel"))
            .and_then(|channel| channel.as_str())
            .map(str::to_string);

        let mut transaction = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(transaction.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let projection = Self::row_projection(is_postgres);
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            INSERT INTO feedback_requests (
                org_id, task_id, feedback_type, question, options,
                attachments, context, session_id, content_dir, timeout,
                status, created_at, updated_at, expires_at,
                origin, origin_channel, relayed_from, relay_key, delivery_state, questions,
                reframes, tags
            )
            VALUES ({org_expression}, ?, ?, ?, {json_expression}, {json_expression},
                    {json_expression}, ?, ?, ?, 'pending', {timestamp_expression},
                    {timestamp_expression}, {timestamp_expression},
                    {json_expression}, ?, {json_expression}, ?, 'pending', {json_expression},
                    {json_expression}, {json_expression})
            RETURNING {projection},
                      NULL AS delivery_operation_state
            "#,
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&params.task_id)
            .bind(params.feedback_type.to_string())
            .bind(&params.question)
            .bind(&options_json)
            .bind(&attachments_json)
            .bind(&context_json)
            .bind(&params.session_id)
            .bind(&params.content_dir)
            .bind(&params.timeout)
            .bind(&now)
            .bind(&now)
            .bind(&params.expires_at)
            .bind(&origin_json)
            .bind(&origin_channel)
            .bind(&relayed_from_json)
            .bind(&relay_key)
            .bind(&questions_json)
            .bind(&reframes_json)
            .bind(&tags_json)
            .fetch_one(&mut *transaction)
            .await?;

        let record = Self::map_row(&row)?;
        // SQLite's SQLx executor returns from `fetch_one` after receiving the
        // first RETURNING row, before its worker necessarily steps the statement
        // to DONE. An explicit commit is queued behind that statement and makes
        // the inserted row visible to other pooled connections before this API
        // returns. See https://github.com/launchbadge/sqlx/blob/v0.8.0/sqlx-sqlite/src/connection/executor.rs.
        transaction.commit().await?;
        Ok(record)
    }

    /// Get a feedback request by its ID.
    ///
    /// Only returns the feedback request if it belongs to the current tenant.
    pub async fn get(&self, id: FeedbackRequestId) -> crate::Result<Option<FeedbackRequestRecord>> {
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let record = self.get_on(tx.as_mut(), id).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Update a feedback request with the given parameters.
    ///
    /// Only non-None fields in UpdateFeedbackRequestParams are updated.
    /// The updated_at timestamp is always refreshed.
    /// Only updates the feedback request if it belongs to the current tenant.
    pub async fn update(
        &self,
        id: FeedbackRequestId,
        params: &UpdateFeedbackRequestParams,
    ) -> crate::Result<FeedbackRequestRecord> {
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let current = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic(format!("Feedback request {} not found", id)))?;

        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        let status = params.status.unwrap_or(current.status);
        let response = match &params.response {
            Some(r) => Some(r.clone()),
            None => current.response,
        };
        let response_json = response.as_ref().map(serde_json::to_string).transpose()?;
        let response_comment = params.response_comment.clone().or(current.response_comment);
        // A `None` responder leaves the stored value intact, so a later
        // expiry/withdrawal transition (which carries no responder) never erases
        // a previously stamped human responder.
        let responder_user_id = params.responder_user_id.clone().or(current.responder_user_id);

        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            UPDATE feedback_requests
            SET status = ?, response = {json_expression}, response_comment = ?,
                updated_at = {timestamp_expression}, responder_user_id = ?,
                answered_at = CASE WHEN ? = 'answered' AND status <> 'answered'
                                   THEN {timestamp_expression} ELSE answered_at END
            WHERE id = ? AND org_id = {org_expression}
              AND delivery_operation_id IS NULL
            "#,
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(status.to_string())
            .bind(&response_json)
            .bind(&response_comment)
            .bind(&now)
            .bind(&responder_user_id)
            .bind(status.to_string())
            .bind(&now)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::generic(format!(
                "Cannot update feedback request {id}: a durable delivery operation owns finalization"
            )));
        }
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve updated feedback request"))?;
        tx.commit().await?;
        Ok(record)
    }

    /// List feedback requests for a task.
    ///
    /// Only returns feedback requests that belong to the current tenant.
    pub async fn list_by_task(&self, task_id: &str) -> crate::Result<Vec<FeedbackRequestRecord>> {
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let projection = Self::row_projection(is_postgres);
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            SELECT {projection},
                   (SELECT state FROM session_delivery_operations delivery
                     WHERE delivery.operation_id = feedback_requests.delivery_operation_id)
                     AS delivery_operation_state
            FROM feedback_requests
            WHERE task_id = ? AND org_id = {org_expression}
            ORDER BY created_at DESC
            "#,
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(task_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// List feedback requests with optional filtering.
    ///
    /// Only returns feedback requests that belong to the current tenant.
    /// Expired delivery leases are recovered first, so each record's delivery
    /// state is current; see [`Self::list_as_read`] for a reader that needs
    /// no delivery state.
    pub async fn list(
        &self,
        filter: &FeedbackRequestFilter,
    ) -> crate::Result<Vec<FeedbackRequestRecord>> {
        self.recover_expired_delivery_leases().await?;
        self.list_as_read(filter).await
    }

    /// [`Self::list`] without recovering expired delivery leases first: a
    /// read that writes nothing.
    ///
    /// For a reader on a hot path that needs a request's status, session,
    /// task, question and times, but not the delivery state of its answer:
    /// the inbox, which lists the pending requests on every read
    /// (`specs/Inbox-Prioritization.md` § How the server serves it).
    /// Recovering a lease changes only the delivery operation behind an
    /// answer, never whether the request is pending, so such a reader sees
    /// what [`Self::list`] would show it, and no inbox read opens a write
    /// transaction.
    pub async fn list_as_read(
        &self,
        filter: &FeedbackRequestFilter,
    ) -> crate::Result<Vec<FeedbackRequestRecord>> {
        let mut tx = self.begin_operation().await?;
        // Build the query dynamically based on filter options
        // Always include org_id filter for security
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let projection = Self::row_projection(is_postgres);
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let mut sql = format!(
            "SELECT {projection}, \
             (SELECT state FROM session_delivery_operations delivery \
               WHERE delivery.operation_id = feedback_requests.delivery_operation_id) \
               AS delivery_operation_state \
             FROM feedback_requests WHERE org_id = {org_expression}",
        );

        if filter.task_id.is_some() {
            sql.push_str(" AND task_id = ?");
        }

        if filter.status.is_some() {
            sql.push_str(" AND status = ?");
        }

        if filter.feedback_type.is_some() {
            sql.push_str(" AND feedback_type = ?");
        }

        if filter.session_id.is_some() {
            sql.push_str(" AND session_id = ?");
        }

        if filter.origin_channel.is_some() {
            sql.push_str(" AND origin_channel = ?");
        }

        if filter.reframes_item_id.is_some() {
            // `reframes` is JSONB on PostgreSQL and JSON text on SQLite.
            sql.push_str(if is_postgres {
                " AND reframes ->> 'inboxItemId' = ?"
            } else {
                " AND json_extract(reframes, '$.inboxItemId') = ?"
            });
        }

        match filter.order {
            FeedbackRequestOrder::NewestCreated => {
                sql.push_str(" ORDER BY created_at DESC, id DESC");
            }
            // `updated_at` is NOT NULL, so the fallback leaves no NULL key
            // in practice; NULLS LAST still keeps an unknown time behind every
            // known one. PostgreSQL compares the `timestamptz` values
            // themselves. SQLite stores text, so the key is `julianday`, which
            // reads both the RFC 3339 form (`…T…Z`, what the store writes) and
            // the `YYYY-MM-DD HH:MM:SS` form, and orders them as times rather
            // than as strings (https://sqlite.org/lang_datefunc.html). SQLite
            // already sorts NULL lowest, hence last under DESC.
            FeedbackRequestOrder::NewestAnswered if is_postgres => {
                sql.push_str(" ORDER BY COALESCE(answered_at, updated_at) DESC NULLS LAST, id DESC")
            }
            FeedbackRequestOrder::NewestAnswered => {
                sql.push_str(" ORDER BY julianday(COALESCE(answered_at, updated_at)) DESC, id DESC")
            }
        }

        // LIMIT/OFFSET cannot use prepared statement parameters (database limitation)
        // Validate explicitly to prevent SQL injection
        if let Some(limit) = filter.limit {
            if !(0..=10000).contains(&limit) {
                return Err(crate::Error::generic("Invalid limit value"));
            }
        }
        if let Some(offset) = filter.offset {
            if offset < 0 {
                return Err(crate::Error::generic("Invalid offset value"));
            }
        }
        // A tag filter compares in Unicode lower case, which neither backend's
        // `lower()` does alike (SQLite folds ASCII only), so it is applied to
        // the rows below and the page is cut after it.
        if filter.tag.is_none() {
            if let Some(limit) = filter.limit {
                sql.push_str(&format!(" LIMIT {limit}"));
            }
            if let Some(offset) = filter.offset {
                sql.push_str(&format!(" OFFSET {}", offset));
            }
        }

        let sql = portable_conn(tx.as_mut(), &sql);
        let mut query = sqlx::query(&sql);

        // Bind org_id first
        query = query.bind(self.tenant.org_id().as_str());

        if let Some(ref task_id) = filter.task_id {
            query = query.bind(task_id);
        }

        if let Some(status) = filter.status {
            query = query.bind(status.to_string());
        }

        if let Some(feedback_type) = filter.feedback_type {
            query = query.bind(feedback_type.to_string());
        }

        if let Some(ref session_id) = filter.session_id {
            query = query.bind(session_id);
        }

        if let Some(ref origin_channel) = filter.origin_channel {
            query = query.bind(origin_channel);
        }

        if let Some(ref item_id) = filter.reframes_item_id {
            query = query.bind(item_id);
        }

        let rows = query.fetch_all(tx.as_mut()).await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        if let Some(tag) = &filter.tag {
            let wanted = tag.to_lowercase();
            result.retain(|record| record.tags.iter().any(|t| t.to_lowercase() == wanted));
            let offset = usize::try_from(filter.offset.unwrap_or(0)).unwrap_or(usize::MAX);
            result = result.into_iter().skip(offset).collect();
            if let Some(limit) = filter.limit {
                result.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
            }
        }
        Ok(result)
    }

    /// Change a request's tags at any time, whatever its status
    /// (`specs/Agent-Feedback.md` § Tags, AFB-REQ8): `apply` is given the
    /// tags the request carries now, read under the row's write lock, and
    /// returns the tags it should carry, or why the change is refused. The
    /// read and the write are one transaction, so two concurrent changes are
    /// ordered and neither is lost.
    pub async fn update_tags<F>(
        &self,
        id: FeedbackRequestId,
        apply: F,
    ) -> crate::Result<FeedbackTagsUpdate>
    where
        F: FnOnce(&[String]) -> Result<Vec<String>, String>,
    {
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        // The write lock before the read, as in `set_exploration`: on SQLite
        // (WAL) a transaction that has read cannot wait for the write lock
        // (SQLITE_BUSY_SNAPSHOT), and on PostgreSQL this takes the row lock.
        let lock = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET updated_at = updated_at \
                 WHERE id = ? AND org_id = {org_expression}"
            ),
        );
        sqlx::query(&lock)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        let Some(current) = self.get_on(tx.as_mut(), id).await? else {
            let _ = tx.rollback().await;
            return Ok(FeedbackTagsUpdate::NotFound);
        };
        let tags = match apply(&current.tags) {
            Ok(tags) => tags,
            Err(refusal) => {
                let _ = tx.rollback().await;
                return Ok(FeedbackTagsUpdate::Refused(refusal));
            }
        };
        if tags == current.tags {
            tx.commit().await?;
            return Ok(FeedbackTagsUpdate::Updated {
                record: Box::new(current),
                changed: false,
            });
        }
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET tags = {json_expression}, \
                 updated_at = {timestamp_expression} \
                 WHERE id = ? AND org_id = {org_expression}"
            ),
        );
        sqlx::query(&sql)
            .bind(serde_json::to_string(&tags)?)
            .bind(&now)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Tagged feedback request disappeared"))?;
        tx.commit().await?;
        Ok(FeedbackTagsUpdate::Updated {
            record: Box::new(record),
            changed: true,
        })
    }

    /// Get pending feedback requests for a task.
    ///
    /// Only returns feedback requests that belong to the current tenant.
    pub async fn list_pending_by_task(
        &self,
        task_id: &str,
    ) -> crate::Result<Vec<FeedbackRequestRecord>> {
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let projection = Self::row_projection(is_postgres);
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            SELECT {projection},
                   (SELECT state FROM session_delivery_operations delivery
                     WHERE delivery.operation_id = feedback_requests.delivery_operation_id)
                     AS delivery_operation_state
            FROM feedback_requests
            WHERE task_id = ? AND status = 'pending' AND org_id = {org_expression}
            ORDER BY created_at ASC
            "#,
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(task_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// Delete a feedback request by its ID.
    ///
    /// Only deletes the feedback request if it belongs to the current tenant.
    pub async fn delete(&self, id: FeedbackRequestId) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let org_expression = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "DELETE FROM feedback_requests WHERE id = ? AND org_id = {org_expression} \
                 AND delivery_operation_id IS NULL"
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::generic(format!(
                "Cannot delete feedback request {id}: it is absent or has a durable delivery reservation"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record how the request was delivered on its origin channel (the JSON
    /// `FeedbackChannelDelivery`), replacing any earlier record.
    ///
    /// Independent of the request's status and of any durable answer-delivery
    /// reservation: the channel delivery is the announcement side of the
    /// request, and a retraction must be recordable on a request that was
    /// just withdrawn.
    pub async fn set_channel_delivery(
        &self,
        id: FeedbackRequestId,
        delivery: &serde_json::Value,
    ) -> crate::Result<FeedbackRequestRecord> {
        let delivery_json = serde_json::to_string(delivery)?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET channel_delivery = {json_expression} \
                 WHERE id = ? AND org_id = {org_expression}"
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(&delivery_json)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::generic(format!(
                "Cannot record the channel delivery of feedback request {id}: no such request"
            )));
        }
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Delivered feedback request disappeared"))?;
        tx.commit().await?;
        Ok(record)
    }

    /// The SQL condition a [`FeedbackDeliveryPrecondition`] stands for, and
    /// the claim lease it binds (for `Claimed`). `now` is database time.
    fn delivery_precondition_sql(
        precondition: &FeedbackDeliveryPrecondition,
    ) -> (&'static str, Option<&str>) {
        match precondition {
            FeedbackDeliveryPrecondition::Unclaimed => {
                ("delivery_state = 'pending' AND status = 'pending'", None)
            }
            FeedbackDeliveryPrecondition::Claimed(lease) => (
                "delivery_state = 'in_flight' AND delivery_lease_until = ?",
                Some(lease.as_str()),
            ),
            FeedbackDeliveryPrecondition::ClaimExpired => (
                "delivery_state = 'in_flight' AND delivery_lease_until < ?",
                None,
            ),
        }
    }

    /// Claim the request's channel delivery for `lease_secs` of database time,
    /// moving it to `in_flight`. `from` is [`FeedbackDeliveryPrecondition::Unclaimed`]
    /// for a first attempt, or [`FeedbackDeliveryPrecondition::ClaimExpired`]
    /// to take over an interrupted one.
    ///
    /// Returns the claim's lease -- the token [`Self::record_channel_delivery`]
    /// needs -- or `None` when the precondition no longer holds: another
    /// deliverer claimed or finished it first, or the request is no longer
    /// pending. A caller that gets `None` must not send.
    pub async fn claim_channel_delivery(
        &self,
        id: FeedbackRequestId,
        from: &FeedbackDeliveryPrecondition,
        lease_secs: i64,
    ) -> crate::Result<Option<String>> {
        if matches!(from, FeedbackDeliveryPrecondition::Claimed(_)) {
            return Err(crate::Error::generic(
                "a held feedback delivery claim cannot be claimed again",
            ));
        }
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let lease = crate::db_time::db_now_plus_conn(tx.as_mut(), lease_secs).await?;
        let (condition, _) = Self::delivery_precondition_sql(from);
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests \
                 SET delivery_state = 'in_flight', delivery_lease_until = ? \
                 WHERE id = ? AND org_id = {org_expression} AND {condition}"
            ),
        );
        let mut query =
            sqlx::query(&sql).bind(&lease).bind(id.0).bind(self.tenant.org_id().as_str());
        if matches!(from, FeedbackDeliveryPrecondition::ClaimExpired) {
            query = query.bind(&now);
        }
        let affected = query.execute(tx.as_mut()).await?.rows_affected();
        tx.commit().await?;
        Ok((affected == 1).then_some(lease))
    }

    /// Record the outcome of delivering the request on its origin channel (the
    /// JSON `FeedbackChannelDelivery`) and mark the delivery `done` -- only if
    /// `from` still holds.
    ///
    /// A delivery that reached the channel (`"state": "delivered"`) on a
    /// request that was withdrawn while it was being sent is not `done`: the
    /// withdrawal could not retract a message that did not exist yet, so the
    /// retraction is now owed. The row stays `in_flight` under the same lease,
    /// so the caller -- still the claim's holder -- retracts it and records
    /// that with [`Self::record_channel_retraction`]; if the caller dies first,
    /// the lease expires and a recovery sweep finds the withdrawn request
    /// with a live delivery and retracts it. The returned record's status
    /// tells the caller which case it is in.
    ///
    /// Returns the updated record, or `None` when the precondition no longer
    /// holds (another deliverer recorded first, or the caller's claim was
    /// taken over after its lease expired); nothing is written then.
    pub async fn record_channel_delivery(
        &self,
        id: FeedbackRequestId,
        from: &FeedbackDeliveryPrecondition,
        delivery: &serde_json::Value,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        let next_state = if channel_delivery_owes_retraction(delivery) {
            DeliverySettlement::RetractIfWithdrawn
        } else {
            DeliverySettlement::Done
        };
        self.settle_channel_delivery(id, from, Some(delivery), next_state).await
    }

    /// Record the retraction of a withdrawn request's delivery (the JSON
    /// `FeedbackChannelDelivery` as it now stands, or `None` to leave the
    /// recorded one as it is) and mark the delivery `done`, only while the
    /// caller holds the claim `lease`. Unlike [`Self::record_channel_delivery`]
    /// this never re-arms: it records a final outcome -- the retraction, or a
    /// failure that will repeat (the delivery says so). A failure that may
    /// pass is recorded with [`Self::retry_channel_retraction`] instead.
    pub async fn record_channel_retraction(
        &self,
        id: FeedbackRequestId,
        lease: &str,
        delivery: Option<&serde_json::Value>,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        self.settle_channel_delivery(
            id,
            &FeedbackDeliveryPrecondition::Claimed(lease.to_string()),
            delivery,
            DeliverySettlement::Done,
        )
        .await
    }

    /// [`Self::record_channel_delivery`] for an outcome that is final only
    /// while the request is not withdrawn: the interrupted send a recovery
    /// sweep records as failed (or as written to a surface) without knowing
    /// whether it reached the channel. Returns `None`, writing nothing, when
    /// `from` no longer holds *or* the request was withdrawn meanwhile -- a
    /// withdrawn request's interrupted send is an owed retraction, which the
    /// caller must finish instead of closing it as a failure. A request
    /// answered or expired meanwhile is recorded: nothing is owed for it, and
    /// leaving its expired claim behind would put it in every later backlog.
    pub async fn record_channel_delivery_unless_withdrawn(
        &self,
        id: FeedbackRequestId,
        from: &FeedbackDeliveryPrecondition,
        delivery: &serde_json::Value,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        self.settle_channel_delivery(
            id,
            from,
            Some(delivery),
            DeliverySettlement::DoneUnlessWithdrawn,
        )
        .await
    }

    async fn settle_channel_delivery(
        &self,
        id: FeedbackRequestId,
        from: &FeedbackDeliveryPrecondition,
        delivery: Option<&serde_json::Value>,
        settlement: DeliverySettlement,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        let delivery_json = delivery.map(serde_json::to_string).transpose()?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let (condition, lease) = Self::delivery_precondition_sql(from);
        let delivery_assignment = if delivery_json.is_some() {
            format!("channel_delivery = {json_expression}, ")
        } else {
            String::new()
        };
        let status_condition = match settlement {
            DeliverySettlement::DoneUnlessWithdrawn => " AND status <> 'withdrawn'",
            DeliverySettlement::Done | DeliverySettlement::RetractIfWithdrawn => "",
        };
        // SET expressions read the row as it was before the update, so the
        // lease kept for an owed retraction is the one `from` matched.
        let state_assignment = match settlement {
            DeliverySettlement::Done | DeliverySettlement::DoneUnlessWithdrawn => {
                "delivery_state = 'done', delivery_lease_until = NULL"
            }
            DeliverySettlement::RetractIfWithdrawn => {
                "delivery_state = CASE WHEN status = 'withdrawn' THEN 'in_flight' ELSE 'done' END, \
                 delivery_lease_until = CASE WHEN status = 'withdrawn' \
                     THEN delivery_lease_until ELSE NULL END"
            }
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests \
                 SET {delivery_assignment}{state_assignment} \
                 WHERE id = ? AND org_id = {org_expression} AND {condition}{status_condition}"
            ),
        );
        let mut query = sqlx::query(&sql);
        if let Some(delivery_json) = &delivery_json {
            query = query.bind(delivery_json);
        }
        query = query.bind(id.0).bind(self.tenant.org_id().as_str());
        match from {
            FeedbackDeliveryPrecondition::Unclaimed => {}
            FeedbackDeliveryPrecondition::Claimed(_) => query = query.bind(lease),
            FeedbackDeliveryPrecondition::ClaimExpired => query = query.bind(&now),
        }
        let affected = query.execute(tx.as_mut()).await?.rows_affected();
        if affected != 1 {
            tx.rollback().await?;
            return Ok(None);
        }
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Delivered feedback request disappeared"))?;
        tx.commit().await?;
        Ok(Some(record))
    }

    /// Put off the next attempt at the request's channel delivery for
    /// `delay_secs` of database time, because the attempt could not even be
    /// planned (reading the tenant's channels failed transiently) -- only if
    /// `from` still holds. Nothing is recorded on the request: the outcome is
    /// still unknown, and a recovery sweep tries again once the delay has
    /// passed ([`Self::list_delivery_backlog`] skips it until then), so a
    /// store outage is retried at that pace rather than on every pass.
    ///
    /// From [`FeedbackDeliveryPrecondition::Unclaimed`] the row stays
    /// `pending` with a retry time; from `ClaimExpired` or a held
    /// `Claimed` lease it stays `in_flight` with a lease nobody holds that
    /// expires at the retry time (the claim is released). Returns whether
    /// the deferral was written.
    pub async fn defer_channel_delivery(
        &self,
        id: FeedbackRequestId,
        from: &FeedbackDeliveryPrecondition,
        delay_secs: i64,
    ) -> crate::Result<bool> {
        Ok(self.postpone_channel_delivery(id, from, None, delay_secs).await?.is_some())
    }

    /// Record that an attempt to retract a withdrawn request's delivery
    /// failed for a reason that may pass (the channel was unreachable), and
    /// schedule the next attempt `delay_secs` of database time from now --
    /// only while the caller holds the claim `lease`. `delivery` is the
    /// `FeedbackChannelDelivery` as it now stands (still owing its
    /// retraction, with the error and the attempt count).
    ///
    /// The row stays `in_flight` with a lease nobody holds that expires at
    /// the retry time, so the retraction stays owed and a recovery sweep
    /// takes it over then ([`Self::list_delivery_backlog`]); unlike
    /// [`Self::record_channel_retraction`] nothing is final. Returns the
    /// updated record, or `None` when the claim was lost (nothing written).
    pub async fn retry_channel_retraction(
        &self,
        id: FeedbackRequestId,
        lease: &str,
        delivery: &serde_json::Value,
        delay_secs: i64,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        self.postpone_channel_delivery(
            id,
            &FeedbackDeliveryPrecondition::Claimed(lease.to_string()),
            Some(delivery),
            delay_secs,
        )
        .await
    }

    /// Move the delivery's `delivery_lease_until` to `delay_secs` of database
    /// time from now, keeping its state, and (with `delivery`) replace the
    /// recorded `FeedbackChannelDelivery` -- only if `from` still holds.
    /// The shared write behind [`Self::defer_channel_delivery`] and
    /// [`Self::retry_channel_retraction`].
    async fn postpone_channel_delivery(
        &self,
        id: FeedbackRequestId,
        from: &FeedbackDeliveryPrecondition,
        delivery: Option<&serde_json::Value>,
        delay_secs: i64,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        let delivery_json = delivery.map(serde_json::to_string).transpose()?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let retry_at = crate::db_time::db_now_plus_conn(tx.as_mut(), delay_secs).await?;
        let (condition, lease) = Self::delivery_precondition_sql(from);
        let delivery_assignment = if delivery_json.is_some() {
            format!(", channel_delivery = {json_expression}")
        } else {
            String::new()
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET delivery_lease_until = ?{delivery_assignment} \
                 WHERE id = ? AND org_id = {org_expression} AND {condition}"
            ),
        );
        let mut query = sqlx::query(&sql).bind(&retry_at);
        if let Some(delivery_json) = &delivery_json {
            query = query.bind(delivery_json);
        }
        query = query.bind(id.0).bind(self.tenant.org_id().as_str());
        match from {
            FeedbackDeliveryPrecondition::Unclaimed => {}
            FeedbackDeliveryPrecondition::Claimed(_) => query = query.bind(lease),
            FeedbackDeliveryPrecondition::ClaimExpired => query = query.bind(&now),
        }
        let affected = query.execute(tx.as_mut()).await?.rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Ok(None);
        }
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Postponed feedback request disappeared"))?;
        tx.commit().await?;
        Ok(Some(record))
    }

    /// The requests, across every tenant, whose channel delivery a sweep must
    /// finish: pending requests never attempted and created before
    /// `unclaimed_older_than_secs` ago (younger ones belong to the handler that
    /// is creating them) whose retry time, if a sweep deferred them, has
    /// passed; and claims whose lease has expired -- interrupted sends, and
    /// retractions owed by withdrawn requests. Oldest first, at most `limit`.
    ///
    /// Cross-tenant by nature, hence the [`crate::SystemContext`]: run it on
    /// the background-worker pool, and act on each item through a store scoped
    /// to its `org_id`.
    pub async fn list_delivery_backlog(
        pool: &AnyPool,
        _system: &crate::SystemContext,
        unclaimed_older_than_secs: i64,
        limit: i64,
    ) -> crate::Result<Vec<FeedbackDeliveryBacklogItem>> {
        let mut conn = pool.acquire().await?;
        let is_postgres = crate::db_time::conn_is_postgres(conn.as_mut());
        let now = crate::db_time::db_now_conn(conn.as_mut()).await?;
        let created_before =
            crate::db_time::db_now_plus_conn(conn.as_mut(), -unclaimed_older_than_secs).await?;
        let (id_projection, org_projection, timestamp_expression) = if is_postgres {
            (
                "CAST(id AS BIGINT)",
                "CAST(org_id AS TEXT)",
                "CAST(? AS TIMESTAMPTZ)",
            )
        } else {
            ("id", "org_id", "?")
        };
        let sql = portable_conn(
            conn.as_mut(),
            &format!(
                "SELECT {id_projection} AS id, {org_projection} AS org_id, delivery_state \
                 FROM feedback_requests \
                 WHERE (delivery_state = 'pending' AND status = 'pending' \
                        AND origin IS NOT NULL AND created_at < {timestamp_expression} \
                        AND (delivery_lease_until IS NULL OR delivery_lease_until < ?)) \
                    OR (delivery_state = 'in_flight' AND delivery_lease_until < ?) \
                 ORDER BY id LIMIT ?"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(&created_before)
            .bind(&now)
            .bind(&now)
            .bind(limit)
            .fetch_all(conn.as_mut())
            .await?;
        rows.iter()
            .map(|row| {
                let state: String = row.try_get(2)?;
                Ok(FeedbackDeliveryBacklogItem {
                    id: FeedbackRequestId(row.try_get(0)?),
                    org_id: row.try_get(1)?,
                    interrupted: state == "in_flight",
                })
            })
            .collect()
    }

    /// Record the speculative exploration of this request's candidate answers
    /// (the JSON `FeedbackExploration`), replacing the earlier record.
    ///
    /// `expected` is the record the caller validated the new one against
    /// (`None` when there was none). The write is conditional on it still
    /// being the stored record, so two explorers updating concurrently cannot
    /// silently overwrite each other's decisions: the loser gets `Ok(None)`,
    /// writes nothing, and re-reads. The successor rules themselves (pruning
    /// is final, answers are only added) are the caller's, because they are
    /// part of the wire contract rather than of storage.
    pub async fn set_exploration(
        &self,
        id: FeedbackRequestId,
        expected: Option<&serde_json::Value>,
        exploration: &serde_json::Value,
    ) -> crate::Result<Option<FeedbackRequestRecord>> {
        let exploration_json = serde_json::to_string(exploration)?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        // Take the write lock before the read. The update below is
        // conditional on what this transaction reads, so it must not read
        // first: on SQLite (WAL) a transaction that has read cannot wait for
        // the write lock, because another writer's commit makes its snapshot
        // stale, and SQLite answers SQLITE_BUSY_SNAPSHOT ("database is
        // locked") at once, whatever the busy timeout. A write as the first
        // statement is retried under the busy timeout with a fresh snapshot,
        // as `BEGIN IMMEDIATE` would be
        // (<https://www.sqlite.org/rescode.html#busy_snapshot>). On
        // PostgreSQL it takes the row lock, so two explorers are ordered.
        let lock = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET updated_at = updated_at \
                 WHERE id = ? AND org_id = {org_expression}"
            ),
        );
        sqlx::query(&lock)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        let current = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic(format!("No feedback request {id}")))?;
        if current.exploration.as_ref() != expected {
            let _ = tx.rollback().await;
            return Ok(None);
        }
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET exploration = {json_expression}, \
                 updated_at = {timestamp_expression} \
                 WHERE id = ? AND org_id = {org_expression}"
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(&exploration_json)
            .bind(&now)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::generic(format!(
                "Cannot record the exploration of feedback request {id}: no such request"
            )));
        }
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Explored feedback request disappeared"))?;
        tx.commit().await?;
        Ok(Some(record))
    }

    /// Withdraw a feedback request (set status to withdrawn).
    pub async fn withdraw(&self, id: FeedbackRequestId) -> crate::Result<FeedbackRequestRecord> {
        self.withdraw_with_channel_delivery(id, None).await
    }

    /// Withdraw a feedback request and, in the same write, record what became
    /// of its channel delivery (the JSON `FeedbackChannelDelivery`, normally
    /// its retraction). `None` leaves the recorded delivery as it is.
    ///
    /// One write rather than [`Self::withdraw`] followed by
    /// [`Self::set_channel_delivery`], so no reader can see the request
    /// withdrawn while its delivery still claims to be live on the channel,
    /// and an interruption between the two cannot leave it that way.
    ///
    /// With `None` the caller retracted nothing -- because it saw no live
    /// delivery, or could not reach the channel's configuration -- and the
    /// write keeps the retraction obligation durable in every interleaving:
    ///
    /// - a delivery still `in_flight` (a send claimed and not yet recorded)
    ///   stays so: its holder finds the request withdrawn when it records the
    ///   outcome and retracts ([`Self::record_channel_delivery`]), or, if the
    ///   holder died, the sweep does once the lease expires;
    /// - a delivery recorded live (`done` with `"state": "delivered"`) -- the
    ///   caller read the row before the send was recorded, or chose not to
    ///   retract now -- is put back `in_flight` with an already-expired lease,
    ///   so the caller (or, failing that, the next sweep) claims it with
    ///   [`FeedbackDeliveryPrecondition::ClaimExpired`] and retracts it.
    ///
    /// "Recorded live" includes a send whose outcome is unknown
    /// (`"state": "failed"` with `"outcomeUnknown": true`): the question may
    /// be on the channel, and its retraction is a withdrawal notice.
    pub async fn withdraw_with_channel_delivery(
        &self,
        id: FeedbackRequestId,
        delivery: Option<&serde_json::Value>,
    ) -> crate::Result<FeedbackRequestRecord> {
        match delivery {
            Some(delivery) => self.withdraw_recording(id, WithdrawalDelivery::Settled(delivery)),
            None => self.withdraw_recording(id, WithdrawalDelivery::Unretracted),
        }
        .await
    }

    /// Withdraw a feedback request whose retraction the caller attempted and
    /// which failed for a reason that may pass (the channel was unreachable),
    /// in one write: the request becomes withdrawn, `delivery` (the
    /// `FeedbackChannelDelivery` still owing its retraction, with the error
    /// and attempt count) is recorded, and the delivery is put `in_flight`
    /// with a lease nobody holds that expires `retry_after_secs` of database
    /// time from now, when a recovery sweep takes the retraction over (see
    /// [`Self::retry_channel_retraction`]). Fails as
    /// [`Self::withdraw_with_channel_delivery`] does when the request can no
    /// longer be withdrawn.
    pub async fn withdraw_with_retraction_retry(
        &self,
        id: FeedbackRequestId,
        delivery: &serde_json::Value,
        retry_after_secs: i64,
    ) -> crate::Result<FeedbackRequestRecord> {
        self.withdraw_recording(
            id,
            WithdrawalDelivery::RetryRetraction {
                delivery,
                retry_after_secs,
            },
        )
        .await
    }

    async fn withdraw_recording(
        &self,
        id: FeedbackRequestId,
        delivery: WithdrawalDelivery<'_>,
    ) -> crate::Result<FeedbackRequestRecord> {
        let delivery_json = match delivery {
            WithdrawalDelivery::Unretracted => None,
            WithdrawalDelivery::Settled(delivery)
            | WithdrawalDelivery::RetryRetraction { delivery, .. } => {
                Some(serde_json::to_string(delivery)?)
            }
        };
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let retry_at = match delivery {
            WithdrawalDelivery::RetryRetraction {
                retry_after_secs, ..
            } => Some(crate::db_time::db_now_plus_conn(tx.as_mut(), retry_after_secs).await?),
            WithdrawalDelivery::Unretracted | WithdrawalDelivery::Settled(_) => None,
        };
        let delivery_assignment = match delivery {
            WithdrawalDelivery::Settled(_) => format!(", channel_delivery = {json_expression}"),
            WithdrawalDelivery::RetryRetraction { .. } => format!(
                ", channel_delivery = {json_expression}, delivery_state = 'in_flight', \
                   delivery_lease_until = ?"
            ),
            WithdrawalDelivery::Unretracted => {
                let owed = owed_retraction_sql(is_postgres);
                format!(
                    ", delivery_state = CASE WHEN delivery_state = 'done' AND {owed} \
                         THEN 'in_flight' ELSE delivery_state END, \
                       delivery_lease_until = CASE WHEN delivery_state = 'done' AND {owed} \
                         THEN '{OWED_RETRACTION_LEASE}' ELSE delivery_lease_until END"
                )
            }
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET status = 'withdrawn', \
                 updated_at = {timestamp_expression}{delivery_assignment} \
                 WHERE id = ? AND org_id = {org_expression} AND status = 'pending' \
                   AND delivery_operation_id IS NULL"
            ),
        );
        let mut query = sqlx::query(&sql).bind(&now);
        if let Some(delivery_json) = &delivery_json {
            query = query.bind(delivery_json);
        }
        if let Some(retry_at) = &retry_at {
            query = query.bind(retry_at);
        }
        let affected = query
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::generic(format!(
                "Cannot withdraw feedback request {id}: it is not pending or has a durable delivery reservation"
            )));
        }
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Withdrawn feedback request disappeared"))?;
        tx.commit().await?;
        Ok(record)
    }

    /// Submit a response to a feedback request.
    ///
    /// `responder_user_id` is the authenticated platform user answering the
    /// request; it is stamped onto the row so Platform-Analytics PM0 can
    /// attribute the human-response latency to the responder (not the task
    /// owner). Pass `None` outside an authenticated platform context.
    pub async fn respond(
        &self,
        id: FeedbackRequestId,
        response: serde_json::Value,
        response_comment: Option<String>,
        responder_user_id: Option<String>,
    ) -> crate::Result<FeedbackRequestRecord> {
        let response_json = serde_json::to_string(&response)?;
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let json_expression = if is_postgres { "CAST(? AS JSONB)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE feedback_requests SET status = 'answered', \
                 response = {json_expression}, response_comment = ?, responder_user_id = ?, \
                 updated_at = {timestamp_expression}, answered_at = {timestamp_expression} \
                 WHERE id = ? AND org_id = {org_expression} AND status = 'pending' \
                   AND delivery_operation_id IS NULL \
                   AND (expires_at IS NULL OR expires_at > {timestamp_expression})"
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(response_json)
            .bind(response_comment)
            .bind(responder_user_id)
            .bind(&now)
            .bind(&now)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .bind(&now)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if affected != 1 {
            let _ = tx.rollback().await;
            return Err(crate::Error::Conflict(format!(
                "Cannot respond to feedback request {id}: it is not pending, has expired, or has a \
                 durable delivery reservation"
            )));
        }
        let record = self
            .get_on(tx.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Answered feedback request disappeared"))?;
        tx.commit().await?;
        Ok(record)
    }

    /// Expire feedback requests that have passed their expiration time.
    ///
    /// Only expires feedback requests belonging to the current tenant.
    /// Returns the number of requests that were expired.
    pub async fn expire_overdue(&self) -> crate::Result<usize> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let mut tx = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(tx.as_mut());
        let org_expression = if is_postgres { "CAST(? AS UUID)" } else { "?" };
        let timestamp_expression = if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                r#"
            UPDATE feedback_requests
            SET status = 'expired', updated_at = {timestamp_expression}
            WHERE status = 'pending' AND expires_at IS NOT NULL
              AND expires_at < {timestamp_expression} AND org_id = {org_expression}
              AND delivery_operation_id IS NULL
            "#,
            ),
        );
        let result = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() as usize)
    }

    /// Helper function to map a database row to a FeedbackRequestRecord.
    ///
    /// Expected column order:
    /// id, task_id, feedback_type, question, options, attachments, context,
    /// session_id, content_dir, timeout, status, response, response_comment,
    /// created_at, updated_at, expires_at, responder_user_id,
    /// delivery_operation_id, origin, channel_delivery, relayed_from,
    /// exploration, answered_at, questions, reframes, delivery_operation_state
    /// (the last three read by name)
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<FeedbackRequestRecord> {
        let feedback_type_str: String = row.try_get(2)?;
        let options_str: Option<String> = row.try_get(4)?;
        let attachments_str: Option<String> = row.try_get(5)?;
        let context_str: Option<String> = row.try_get(6)?;
        let status_str: String = row.try_get(10)?;
        let response_str: Option<String> = row.try_get(11)?;
        let origin_str: Option<String> = row.try_get(18)?;
        let channel_delivery_str: Option<String> = row.try_get(19)?;
        let relayed_from_str: Option<String> = row.try_get(20)?;
        let exploration_str: Option<String> = row.try_get(21)?;
        let questions_str: Option<String> = row.try_get("questions")?;
        let reframes_str: Option<String> = row.try_get("reframes")?;
        let tags_str: Option<String> = row.try_get("tags")?;

        Ok(FeedbackRequestRecord {
            id: FeedbackRequestId(row.try_get(0)?),
            task_id: row.try_get(1)?,
            feedback_type: FeedbackType::from_str(&feedback_type_str)
                .unwrap_or(FeedbackType::Question),
            question: row.try_get(3)?,
            options: options_str.and_then(|s| serde_json::from_str(&s).ok()),
            attachments: attachments_str.and_then(|s| serde_json::from_str(&s).ok()),
            context: context_str.and_then(|s| serde_json::from_str(&s).ok()),
            session_id: row.try_get(7)?,
            content_dir: row.try_get(8)?,
            timeout: row.try_get(9)?,
            status: FeedbackStatus::from_str(&status_str).unwrap_or(FeedbackStatus::Pending),
            response: response_str.and_then(|s| serde_json::from_str(&s).ok()),
            response_comment: row.try_get(12)?,
            created_at: row.try_get(13)?,
            updated_at: row.try_get(14)?,
            expires_at: row.try_get(15)?,
            responder_user_id: row.try_get(16)?,
            delivery_operation_id: row.try_get(17)?,
            origin: origin_str.and_then(|s| serde_json::from_str(&s).ok()),
            channel_delivery: channel_delivery_str.and_then(|s| serde_json::from_str(&s).ok()),
            relayed_from: relayed_from_str.and_then(|s| serde_json::from_str(&s).ok()),
            exploration: exploration_str.and_then(|s| serde_json::from_str(&s).ok()),
            answered_at: row.try_get(22)?,
            questions: questions_str.and_then(|s| serde_json::from_str(&s).ok()),
            reframes: reframes_str.and_then(|s| serde_json::from_str(&s).ok()),
            // A column the migration defaults to `[]`; a value that is not a
            // list of strings reads as no tags rather than failing the read.
            tags: tags_str.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
            delivery_operation_state: row.try_get("delivery_operation_state")?,
        })
    }
}

// =============================================================================
// Login Request Types (Interactive-Login-Requests M0)
// =============================================================================

/// Status of a login request in its lifecycle.
///
/// Mirrors [`FeedbackStatus`] with `Answered` replaced by `Completed`
/// (Interactive-Login-Requests.md §"Lifecycle and data model"). A login request
/// is `Pending` while its browser surface is alive and the requester is blocked,
/// and resolves to exactly one of the three terminal states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginStatus {
    /// Login is needed and not yet completed.
    Pending,
    /// An authenticated session was observed (or the user confirmed).
    Completed,
    /// A generous keep-alive elapsed or an explicit outer bound was reached.
    Expired,
    /// The requester died, or the user cancelled from the card.
    Withdrawn,
}

impl std::fmt::Display for LoginStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoginStatus::Pending => write!(f, "pending"),
            LoginStatus::Completed => write!(f, "completed"),
            LoginStatus::Expired => write!(f, "expired"),
            LoginStatus::Withdrawn => write!(f, "withdrawn"),
        }
    }
}

impl FromStr for LoginStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "pending" => Ok(LoginStatus::Pending),
            "completed" => Ok(LoginStatus::Completed),
            "expired" => Ok(LoginStatus::Expired),
            "withdrawn" => Ok(LoginStatus::Withdrawn),
            _ => Err(format!("Unknown login status: {}", s)),
        }
    }
}

/// What a `login_requests` row is (migration `20261113000200_approval_requests`).
///
/// One durable request substrate serves four kinds, all with the lifecycle
/// of [`LoginStatus`] (`specs/Interactive-Login-Requests.md` § Approval
/// requests, APR-AREQ2 and APR-AREQ4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    /// A provider login (every row that predates the approval kinds).
    #[default]
    Login,
    /// An irreversible outward step an agent prepared, waiting on a person.
    Approval,
    /// A capability granted to one session (APR-AREQ4). `Pending` means in
    /// force, `Withdrawn` revoked, `Expired` past its expiry.
    CapabilityGrant,
    /// A capability policy of one scope (organization or workspace): its
    /// ceiling, defaults and profiles. A single `Pending` record per scope,
    /// edited in place.
    CapabilityPolicy,
}

impl RequestKind {
    /// The kind's stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            RequestKind::Login => "login",
            RequestKind::Approval => "approval",
            RequestKind::CapabilityGrant => "capability_grant",
            RequestKind::CapabilityPolicy => "capability_policy",
        }
    }
}

impl std::fmt::Display for RequestKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RequestKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "login" => Ok(RequestKind::Login),
            "approval" => Ok(RequestKind::Approval),
            "capability_grant" => Ok(RequestKind::CapabilityGrant),
            "capability_policy" => Ok(RequestKind::CapabilityPolicy),
            _ => Err(format!("Unknown request kind: {s}")),
        }
    }
}

/// Unique identifier for a login request in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoginRequestId(pub i64);

impl std::fmt::Display for LoginRequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Database model for login requests.
///
/// A LoginRequestRecord is a top-level durable resource, optionally linked to a
/// task and/or session. Unlike feedback (which is task-centric), a login request
/// is addressable WITHOUT a task or session so a bare `ah ask` can raise and
/// block on one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequestRecord {
    /// Unique identifier for this login request.
    pub id: LoginRequestId,
    /// Target chat service (`chatgpt` / `gemini` / `claude` / …).
    pub provider: String,
    /// Current status of this login request.
    pub status: LoginStatus,
    /// Optional owning task (absent for a bare `ah ask`).
    pub task_id: Option<String>,
    /// Optional parked session to resume through `Session::deliver`.
    pub session_id: Option<String>,
    /// Identity permitted to drive the surface (placeholder in M0).
    pub owner: Option<String>,
    /// Surface descriptor (placeholder in M0).
    pub surface: Option<String>,
    /// The managed automation profile the login must land in.
    pub profile_path: String,
    /// Timestamp when this request was created (ISO 8601 format).
    pub created_at: String,
    /// Timestamp when this request reached a terminal state (ISO 8601 format).
    pub completed_at: Option<String>,
    /// Optional generous outer bound (ISO 8601 format).
    pub expires_at: Option<String>,
    /// What this row is; [`RequestKind::Login`] for a provider login.
    pub kind: RequestKind,
    /// The JSON document of an approval, grant or policy (the step, its
    /// evidence, the decision and the audit trail); `None` for a login. The
    /// store keeps it opaque: its shape is the REST contract's.
    pub approval: Option<serde_json::Value>,
}

impl LoginRequestRecord {
    /// Check if the login request is in a terminal state.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.status,
            LoginStatus::Completed | LoginStatus::Expired | LoginStatus::Withdrawn
        )
    }

    /// Check if the login request is still pending.
    pub fn is_pending(&self) -> bool {
        matches!(self.status, LoginStatus::Pending)
    }
}

/// Parameters for creating a new login request.
#[derive(Debug, Clone)]
pub struct CreateLoginRequestParams {
    /// Target chat service.
    pub provider: String,
    /// Optional owning task.
    pub task_id: Option<String>,
    /// Optional parked session.
    pub session_id: Option<String>,
    /// Identity permitted to drive the surface (placeholder in M0).
    pub owner: Option<String>,
    /// Surface descriptor (placeholder in M0).
    pub surface: Option<String>,
    /// The managed automation profile the login must land in.
    pub profile_path: String,
    /// Optional generous outer bound.
    pub expires_at: Option<String>,
}

/// Parameters for creating an approval request, a capability grant or a
/// capability policy.
#[derive(Debug, Clone)]
pub struct CreateApprovalRequestParams {
    /// Any kind but [`RequestKind::Login`].
    pub kind: RequestKind,
    /// Optional owning task.
    pub task_id: Option<String>,
    /// Optional session parked on the request.
    pub session_id: Option<String>,
    /// Who raised it (an agent) or granted it (a person).
    pub owner: Option<String>,
    /// The approval document (opaque to the store).
    pub approval: serde_json::Value,
    /// The expiry (ISO 8601), after which a pending row becomes `expired`.
    pub expires_at: Option<String>,
}

/// Filter options for listing login requests.
#[derive(Debug, Clone, Default)]
pub struct LoginRequestFilter {
    /// Filter by kind; `None` lists every kind (the expiry sweep). The login
    /// routes pass [`RequestKind::Login`].
    pub kind: Option<RequestKind>,
    /// Filter by task ID.
    pub task_id: Option<String>,
    /// Filter by session ID.
    pub session_id: Option<String>,
    /// Filter by provider.
    pub provider: Option<String>,
    /// Filter by status.
    pub status: Option<LoginStatus>,
    /// Maximum number of results to return.
    pub limit: Option<i64>,
    /// Number of results to skip (for pagination).
    pub offset: Option<i64>,
}

// =============================================================================
// Login Request Store
// =============================================================================

/// Database operations for login requests.
///
/// Provides create / get / list / transition operations for LoginRequestRecord
/// entities, tenant-scoped exactly like [`FeedbackRequestStore`]. A login
/// request is a top-level durable resource addressable without a task or
/// session.
///
/// Every operation runs in its own tenant transaction opened by
/// [`crate::Database::begin_tenant_tx`] for the context's org. On hosted
/// PostgreSQL that transaction carries the signed org context, so the forced
/// `ah_tenant_isolation` policy on `login_requests` binds each statement to
/// that org in the database, not only in the `WHERE` clause. Local SQLite gets
/// an ordinary transaction.
pub struct LoginRequestStore<'a> {
    database: &'a crate::Database,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> LoginRequestStore<'a> {
    /// Create a new LoginRequestStore over the given database and tenant context.
    ///
    /// All operations are automatically scoped to the tenant in the context.
    pub fn new(database: &'a crate::Database, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { database, tenant }
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        self.database.begin_tenant_tx(self.tenant.org_id().as_str()).await
    }

    /// Keep `AnyRow` decoding backend-neutral. sqlx's `Any` driver cannot
    /// decode PostgreSQL TIMESTAMPTZ into the strings of the record model, so
    /// PostgreSQL renders each timestamp as the same ISO-8601 millisecond UTC
    /// string the store writes on SQLite, and widens the INTEGER id.
    fn row_projection(is_postgres: bool) -> String {
        if !is_postgres {
            return "id, provider, status, task_id, session_id, \
                    owner, surface, profile_path, created_at, completed_at, expires_at, \
                    kind, approval"
                .to_string();
        }
        let iso = |column: &str| {
            format!(
                "to_char({column} AT TIME ZONE 'UTC', \
                 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS {column}"
            )
        };
        format!(
            "CAST(id AS BIGINT) AS id, provider, status, task_id, session_id, \
             owner, surface, profile_path, {}, {}, {}, kind, approval",
            iso("created_at"),
            iso("completed_at"),
            iso("expires_at")
        )
    }

    /// Placeholder for a timestamp bound as an ISO-8601 string.
    fn timestamp_parameter(is_postgres: bool) -> &'static str {
        if is_postgres {
            "CAST(? AS TIMESTAMPTZ)"
        } else {
            "?"
        }
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        id: LoginRequestId,
    ) -> crate::Result<Option<LoginRequestRecord>> {
        let projection = Self::row_projection(crate::db_time::conn_is_postgres(conn));
        let sql = portable_conn(
            conn,
            &format!("SELECT {projection} FROM login_requests WHERE id = ? AND org_id = ?"),
        );
        let row = sqlx::query(&sql)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    /// Create a new login request and return the created record.
    pub async fn create(
        &self,
        params: &CreateLoginRequestParams,
    ) -> crate::Result<LoginRequestRecord> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        let mut transaction = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(transaction.as_mut());
        let timestamp = Self::timestamp_parameter(is_postgres);
        let projection = Self::row_projection(is_postgres);
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            INSERT INTO login_requests (
                org_id, provider, status, task_id, session_id,
                owner, surface, profile_path, created_at, completed_at, expires_at
            )
            VALUES (?, ?, 'pending', ?, ?, ?, ?, ?, {timestamp}, NULL, {timestamp})
            RETURNING {projection}
            "#
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&params.provider)
            .bind(&params.task_id)
            .bind(&params.session_id)
            .bind(&params.owner)
            .bind(&params.surface)
            .bind(&params.profile_path)
            .bind(&now)
            .bind(&params.expires_at)
            .fetch_one(&mut *transaction)
            .await?;

        let record = Self::map_row(&row)?;
        // As with feedback creation above, force SQLite's RETURNING statement
        // to DONE and commit before another pooled connection can read the id.
        transaction.commit().await?;
        Ok(record)
    }

    /// Get a login request by its ID (scoped to the current tenant).
    pub async fn get(&self, id: LoginRequestId) -> crate::Result<Option<LoginRequestRecord>> {
        let mut transaction = self.begin_operation().await?;
        let record = self.get_on(transaction.as_mut(), id).await?;
        transaction.commit().await?;
        Ok(record)
    }

    /// Get a **login** request by its ID: a row of another kind (an approval
    /// request, a grant, a policy) is absent here, so the login routes can
    /// never read or move one (an approval is decided only by a person holding
    /// its grant, which `/login-requests/{id}/transition` does not check).
    pub async fn get_login(&self, id: LoginRequestId) -> crate::Result<Option<LoginRequestRecord>> {
        Ok(self.get(id).await?.filter(|record| record.kind == RequestKind::Login))
    }

    /// List login requests with optional filtering (scoped to the current tenant).
    pub async fn list(
        &self,
        filter: &LoginRequestFilter,
    ) -> crate::Result<Vec<LoginRequestRecord>> {
        let mut transaction = self.begin_operation().await?;
        let projection =
            Self::row_projection(crate::db_time::conn_is_postgres(transaction.as_mut()));
        // Always include the org_id filter for security.
        let mut sql = format!("SELECT {projection} FROM login_requests WHERE org_id = ?");

        if filter.task_id.is_some() {
            sql.push_str(" AND task_id = ?");
        }
        if filter.session_id.is_some() {
            sql.push_str(" AND session_id = ?");
        }
        if filter.provider.is_some() {
            sql.push_str(" AND provider = ?");
        }
        if filter.status.is_some() {
            sql.push_str(" AND status = ?");
        }
        if filter.kind.is_some() {
            sql.push_str(" AND kind = ?");
        }

        // Order by the stored column, not the PostgreSQL text projection that
        // carries the same name.
        sql.push_str(" ORDER BY login_requests.created_at DESC");

        // LIMIT/OFFSET cannot use prepared-statement parameters (database
        // limitation); validate explicitly to prevent SQL injection.
        if let Some(limit) = filter.limit {
            if !(0..=10000).contains(&limit) {
                return Err(crate::Error::generic("Invalid limit value"));
            }
            sql.push_str(&format!(" LIMIT {limit}"));
        }
        if let Some(offset) = filter.offset {
            if offset < 0 {
                return Err(crate::Error::generic("Invalid offset value"));
            }
            sql.push_str(&format!(" OFFSET {offset}"));
        }

        let sql = portable_conn(transaction.as_mut(), &sql);
        let mut query = sqlx::query(&sql);
        query = query.bind(self.tenant.org_id().as_str());
        if let Some(ref task_id) = filter.task_id {
            query = query.bind(task_id);
        }
        if let Some(ref session_id) = filter.session_id {
            query = query.bind(session_id);
        }
        if let Some(ref provider) = filter.provider {
            query = query.bind(provider);
        }
        if let Some(status) = filter.status {
            query = query.bind(status.to_string());
        }
        if let Some(kind) = filter.kind {
            query = query.bind(kind.as_str());
        }

        let rows = query.fetch_all(transaction.as_mut()).await?;
        transaction.commit().await?;
        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        Ok(result)
    }

    /// Every organization (`org_id`) holding a request of `kind`, ordered:
    /// what a one-time maintenance step at server start walks, such as the
    /// fill of the capability policies' `admitted` lists
    /// (`ah_rest_server::handlers::capability_policy::upgrade_admitted_at_start`).
    /// It is not scoped to a tenant, like
    /// `ConfigFragmentsStore::list_org_ids_with_fragment`; each organization's
    /// records are then read through a store for that tenant.
    pub async fn org_ids_with_kind(
        database: &crate::Database,
        kind: RequestKind,
    ) -> crate::Result<Vec<String>> {
        let mut conn = database.pool().acquire().await?;
        // Cast for PostgreSQL, whose `org_id` the `Any` driver does not
        // decode as a string otherwise.
        let sql = portable_conn(
            conn.as_mut(),
            "SELECT DISTINCT CAST(org_id AS TEXT) AS org_id FROM login_requests \
             WHERE kind = ? ORDER BY org_id",
        );
        let rows = sqlx::query(&sql).bind(kind.as_str()).fetch_all(conn.as_mut()).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("org_id").map_err(Into::into))
            .collect()
    }

    /// Transition a pending login request into a terminal state.
    ///
    /// Enforces the status-transition guard: only a `Pending` request may
    /// transition, and only into one of the terminal states (`Completed` /
    /// `Expired` / `Withdrawn`). Any attempt to transition a terminal request,
    /// or to transition to `Pending`, is rejected. On a successful transition
    /// the `completed_at` audit timestamp is stamped. The guarded update and
    /// the read-back share one tenant transaction.
    pub async fn transition(
        &self,
        id: LoginRequestId,
        next: LoginStatus,
    ) -> crate::Result<LoginRequestRecord> {
        let terminal_target = matches!(
            next,
            LoginStatus::Completed | LoginStatus::Expired | LoginStatus::Withdrawn
        );
        let mut transaction = self.begin_operation().await?;

        if terminal_target {
            // Make the guarded write the transaction's first statement, as in
            // `TaskStore::update`. A deferred SQLite transaction that reads
            // first and then promotes itself to a writer fails immediately
            // with SQLITE_BUSY (or SQLITE_BUSY_SNAPSHOT) while another
            // connection writes; busy_timeout cannot wait that out. The
            // `status = 'pending'` predicate is the guard, so two concurrent
            // transitions of one request cannot both succeed.
            let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
            let timestamp =
                Self::timestamp_parameter(crate::db_time::conn_is_postgres(transaction.as_mut()));
            let sql = portable_conn(
                transaction.as_mut(),
                &format!(
                    r#"
            UPDATE login_requests
            SET status = ?, completed_at = {timestamp}
            WHERE id = ? AND org_id = ? AND status = 'pending'
            "#
                ),
            );
            let updated = sqlx::query(&sql)
                .bind(next.to_string())
                .bind(&now)
                .bind(id.0)
                .bind(self.tenant.org_id().as_str())
                .execute(transaction.as_mut())
                .await?
                .rows_affected();
            if updated == 1 {
                let record = self.get_on(transaction.as_mut(), id).await?.ok_or_else(|| {
                    crate::Error::generic("Failed to retrieve updated login request")
                })?;
                transaction.commit().await?;
                return Ok(record);
            }
        }

        // Nothing was written: report why, in the guard's order.
        let current = self
            .get_on(transaction.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic(format!("Login request {} not found", id)))?;
        if !current.is_pending() {
            return Err(crate::Error::generic(format!(
                "Cannot transition login request in '{}' status",
                current.status
            )));
        }
        if !terminal_target {
            return Err(crate::Error::generic(format!(
                "Invalid login request transition target '{}'",
                next
            )));
        }
        Err(crate::Error::generic(format!(
            "Login request {} was not transitioned",
            id
        )))
    }

    /// Create an approval request, a capability grant or a capability policy and
    /// return the created record. It starts `Pending`; it has no provider and
    /// no profile, so the login columns hold the placeholders
    /// `approval` and the empty string.
    pub async fn create_approval(
        &self,
        params: &CreateApprovalRequestParams,
    ) -> crate::Result<LoginRequestRecord> {
        if params.kind == RequestKind::Login {
            return Err(crate::Error::generic(
                "create_approval needs an approval kind; use create for a login",
            ));
        }
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let document = serde_json::to_string(&params.approval)
            .map_err(|error| crate::Error::generic(format!("Unserializable approval: {error}")))?;

        let mut transaction = self.begin_operation().await?;
        let is_postgres = crate::db_time::conn_is_postgres(transaction.as_mut());
        let timestamp = Self::timestamp_parameter(is_postgres);
        let projection = Self::row_projection(is_postgres);
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            INSERT INTO login_requests (
                org_id, provider, status, task_id, session_id,
                owner, surface, profile_path, created_at, completed_at, expires_at,
                kind, approval
            )
            VALUES (?, 'approval', 'pending', ?, ?, ?, NULL, '', {timestamp}, NULL, {timestamp}, ?, ?)
            RETURNING {projection}
            "#
            ),
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&params.task_id)
            .bind(&params.session_id)
            .bind(&params.owner)
            .bind(&now)
            .bind(&params.expires_at)
            .bind(params.kind.as_str())
            .bind(document)
            .fetch_one(&mut *transaction)
            .await?;
        let record = Self::map_row(&row)?;
        transaction.commit().await?;
        Ok(record)
    }

    /// Read, change and write back one row's approval document in a single
    /// tenant transaction, optionally moving the row out of `Pending` in the
    /// same step.
    ///
    /// `change` receives the row as stored and its document, edits the
    /// document in place (a decision, an audit entry) and returns the terminal
    /// status to move to, or `None` to leave the status alone. It runs with the
    /// row locked: the first statement is a no-op `UPDATE` of the row, which
    /// takes SQLite's writer lock (a deferred transaction that reads first and
    /// then promotes itself fails with `SQLITE_BUSY` instead of waiting) and
    /// PostgreSQL's row lock, so two concurrent changes (two audit entries, or
    /// an approval racing a revocation) apply one after the other and each
    /// sees the other's result. A status change applies only to a `Pending`
    /// row and only to a terminal target, as in [`Self::transition`]; an error
    /// from `change` rolls the whole step back.
    pub async fn update_approval<F>(
        &self,
        id: LoginRequestId,
        change: F,
    ) -> crate::Result<LoginRequestRecord>
    where
        F: FnOnce(
            &LoginRequestRecord,
            &mut serde_json::Value,
        ) -> crate::Result<Option<LoginStatus>>,
    {
        let mut transaction = self.begin_operation().await?;
        let lock = portable_conn(
            transaction.as_mut(),
            "UPDATE login_requests SET approval = approval WHERE id = ? AND org_id = ?",
        );
        sqlx::query(&lock)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .execute(transaction.as_mut())
            .await?;
        let current = self
            .get_on(transaction.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic(format!("Login request {} not found", id)))?;
        let mut document = current.approval.clone().unwrap_or(serde_json::Value::Null);
        let next = change(&current, &mut document)?;
        if let Some(next) = next {
            if !current.is_pending() {
                return Err(crate::Error::generic(format!(
                    "Cannot transition login request in '{}' status",
                    current.status
                )));
            }
            if matches!(next, LoginStatus::Pending) {
                return Err(crate::Error::generic(format!(
                    "Invalid login request transition target '{}'",
                    next
                )));
            }
        }
        let serialized = serde_json::to_string(&document)
            .map_err(|error| crate::Error::generic(format!("Unserializable approval: {error}")))?;
        let timestamp =
            Self::timestamp_parameter(crate::db_time::conn_is_postgres(transaction.as_mut()));
        match next {
            Some(next) => {
                let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
                let sql = portable_conn(
                    transaction.as_mut(),
                    &format!(
                        "UPDATE login_requests SET status = ?, completed_at = {timestamp}, \
                         approval = ? WHERE id = ? AND org_id = ? AND status = 'pending'"
                    ),
                );
                sqlx::query(&sql)
                    .bind(next.to_string())
                    .bind(&now)
                    .bind(serialized)
                    .bind(id.0)
                    .bind(self.tenant.org_id().as_str())
                    .execute(transaction.as_mut())
                    .await?;
            }
            None => {
                let sql = portable_conn(
                    transaction.as_mut(),
                    "UPDATE login_requests SET approval = ? WHERE id = ? AND org_id = ?",
                );
                sqlx::query(&sql)
                    .bind(serialized)
                    .bind(id.0)
                    .bind(self.tenant.org_id().as_str())
                    .execute(transaction.as_mut())
                    .await?;
            }
        }
        let record = self
            .get_on(transaction.as_mut(), id)
            .await?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve updated login request"))?;
        transaction.commit().await?;
        Ok(record)
    }

    /// Complete a login request (transition to `Completed`).
    pub async fn complete(&self, id: LoginRequestId) -> crate::Result<LoginRequestRecord> {
        self.transition(id, LoginStatus::Completed).await
    }

    /// Withdraw a login request (transition to `Withdrawn`).
    pub async fn withdraw(&self, id: LoginRequestId) -> crate::Result<LoginRequestRecord> {
        self.transition(id, LoginStatus::Withdrawn).await
    }

    /// Expire login requests whose generous outer bound has elapsed.
    ///
    /// Only expires requests belonging to the current tenant. Returns the number
    /// of requests that were expired.
    pub async fn expire_overdue(&self) -> crate::Result<usize> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        let mut transaction = self.begin_operation().await?;
        let timestamp =
            Self::timestamp_parameter(crate::db_time::conn_is_postgres(transaction.as_mut()));
        let sql = portable_conn(
            transaction.as_mut(),
            &format!(
                r#"
            UPDATE login_requests
            SET status = 'expired', completed_at = {timestamp}
            WHERE status = 'pending' AND expires_at IS NOT NULL AND expires_at < {timestamp}
              AND org_id = ?
            "#
            ),
        );
        let result = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(self.tenant.org_id().as_str())
            .execute(transaction.as_mut())
            .await?;
        transaction.commit().await?;

        Ok(result.rows_affected() as usize)
    }

    /// Helper to map a database row to a LoginRequestRecord.
    ///
    /// Expected column order:
    /// id, provider, status, task_id, session_id, owner, surface,
    /// profile_path, created_at, completed_at, expires_at, kind, approval
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<LoginRequestRecord> {
        let status_str: String = row.try_get(2)?;
        let kind_str: String = row.try_get(11)?;
        let approval_str: Option<String> = row.try_get(12)?;

        Ok(LoginRequestRecord {
            id: LoginRequestId(row.try_get(0)?),
            provider: row.try_get(1)?,
            status: LoginStatus::from_str(&status_str).unwrap_or(LoginStatus::Pending),
            task_id: row.try_get(3)?,
            session_id: row.try_get(4)?,
            owner: row.try_get(5)?,
            surface: row.try_get(6)?,
            profile_path: row.try_get(7)?,
            created_at: row.try_get(8)?,
            completed_at: row.try_get(9)?,
            expires_at: row.try_get(10)?,
            kind: RequestKind::from_str(&kind_str).map_err(crate::Error::generic)?,
            approval: approval_str
                .map(|document| serde_json::from_str(&document))
                .transpose()
                .map_err(|error| {
                    crate::Error::generic(format!("Malformed approval document: {error}"))
                })?,
        })
    }
}

// =============================================================================
// Audit Event Types
// =============================================================================

/// Unique identifier for an audit event in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AuditEventId(pub i64);

impl std::fmt::Display for AuditEventId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Type of audit event.
///
/// Categorizes the kind of operation that was audited.
///
/// # Security Event Types (M7: Security Audit and Hardening)
///
/// The following event types are used for security audit logging:
///
/// - `AuthSuccess`: Successful authentication (login, JWT validation)
/// - `AuthFailure`: Failed authentication attempt
/// - `AuthzFailure`: Authorization failure (access denied to resource)
/// - `TenantSwitch`: Tenant context change
/// - `RateLimitExceeded`: Rate limit exceeded
/// - `ResourceCreated`: Security-relevant resource created
/// - `ResourceDeleted`: Security-relevant resource deleted
///
/// See specs/Multi-Tenant-Access-Point.status.org M7 for details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEventType {
    // ==========================================================================
    // Sandbox Events (existing)
    // ==========================================================================
    /// Filesystem access decision (read, write, execute, etc.)
    FsAccessDecision,
    /// Process execution attempt
    ProcessExec,
    /// Network access attempt
    NetworkAccess,

    // ==========================================================================
    // Security Events (M7: Security Audit and Hardening)
    // ==========================================================================
    /// Successful authentication (login, JWT validation)
    AuthSuccess,
    /// Failed authentication attempt (invalid credentials, expired token)
    AuthFailure,
    /// Authorization failure (access denied to resource)
    AuthzFailure,
    /// Tenant context change (for tracking tenant switches)
    TenantSwitch,
    /// Rate limit exceeded for a tenant or IP
    RateLimitExceeded,
    /// Security-relevant resource created (task, session, etc.)
    ResourceCreated,
    /// Security-relevant resource deleted
    ResourceDeleted,
    /// API access (for audit trail of sensitive operations)
    ApiAccess,

    /// Other/unknown event type
    Other(String),
}

impl std::fmt::Display for AuditEventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Sandbox events
            AuditEventType::FsAccessDecision => write!(f, "fs_access_decision"),
            AuditEventType::ProcessExec => write!(f, "process_exec"),
            AuditEventType::NetworkAccess => write!(f, "network_access"),
            // Security events
            AuditEventType::AuthSuccess => write!(f, "auth_success"),
            AuditEventType::AuthFailure => write!(f, "auth_failure"),
            AuditEventType::AuthzFailure => write!(f, "authz_failure"),
            AuditEventType::TenantSwitch => write!(f, "tenant_switch"),
            AuditEventType::RateLimitExceeded => write!(f, "rate_limit_exceeded"),
            AuditEventType::ResourceCreated => write!(f, "resource_created"),
            AuditEventType::ResourceDeleted => write!(f, "resource_deleted"),
            AuditEventType::ApiAccess => write!(f, "api_access"),
            AuditEventType::Other(s) => write!(f, "{}", s),
        }
    }
}

impl FromStr for AuditEventType {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_lowercase().as_str() {
            // Sandbox events
            "fs_access_decision" => AuditEventType::FsAccessDecision,
            "process_exec" => AuditEventType::ProcessExec,
            "network_access" => AuditEventType::NetworkAccess,
            // Security events
            "auth_success" => AuditEventType::AuthSuccess,
            "auth_failure" => AuditEventType::AuthFailure,
            "authz_failure" => AuditEventType::AuthzFailure,
            "tenant_switch" => AuditEventType::TenantSwitch,
            "rate_limit_exceeded" => AuditEventType::RateLimitExceeded,
            "resource_created" => AuditEventType::ResourceCreated,
            "resource_deleted" => AuditEventType::ResourceDeleted,
            "api_access" => AuditEventType::ApiAccess,
            other => AuditEventType::Other(other.to_string()),
        })
    }
}

/// Operation type for filesystem access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsOperation {
    /// Read operation
    Read,
    /// Write operation
    Write,
    /// Execute operation
    Execute,
    /// Delete operation
    Delete,
    /// Create operation
    Create,
    /// Other/unknown operation
    Other(String),
}

impl std::fmt::Display for FsOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FsOperation::Read => write!(f, "read"),
            FsOperation::Write => write!(f, "write"),
            FsOperation::Execute => write!(f, "execute"),
            FsOperation::Delete => write!(f, "delete"),
            FsOperation::Create => write!(f, "create"),
            FsOperation::Other(s) => write!(f, "{}", s),
        }
    }
}

impl FromStr for FsOperation {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_lowercase().as_str() {
            "read" => FsOperation::Read,
            "write" => FsOperation::Write,
            "execute" => FsOperation::Execute,
            "delete" => FsOperation::Delete,
            "create" => FsOperation::Create,
            other => FsOperation::Other(other.to_string()),
        })
    }
}

/// Database model for audit events.
///
/// An AuditEventRecord captures a security-relevant event from the sandbox,
/// such as a filesystem access attempt and whether it was allowed or denied.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEventRecord {
    /// Unique identifier for this audit event
    pub id: AuditEventId,
    /// Session ID that produced this event (optional)
    pub session_id: Option<String>,
    /// Unix timestamp when the event occurred (seconds since epoch)
    pub timestamp: i64,
    /// Type of event
    pub event_type: AuditEventType,
    /// Filesystem path that was accessed
    pub path: String,
    /// Operation type (read, write, execute, etc.)
    pub operation: FsOperation,
    /// Process ID that made the request
    pub pid: i64,
    /// Whether the access was allowed
    pub allowed: bool,
    /// Reason for denial (None if allowed)
    pub reason: Option<String>,
    /// Additional details as JSON
    pub details: Option<serde_json::Value>,
    /// Timestamp when the record was created (ISO 8601 format)
    pub created_at: String,
}

impl AuditEventRecord {
    /// Check if this event represents a denied access
    pub fn is_denied(&self) -> bool {
        !self.allowed
    }

    /// Get a human-readable summary of this event
    pub fn summary(&self) -> String {
        let decision = if self.allowed { "ALLOWED" } else { "DENIED" };
        format!(
            "[{}] {} {} on '{}' (pid: {})",
            decision, self.event_type, self.operation, self.path, self.pid
        )
    }
}

/// Parameters for creating a new audit event.
#[derive(Debug, Clone)]
pub struct CreateAuditEventParams {
    /// Session ID that produced this event (optional)
    pub session_id: Option<String>,
    /// Unix timestamp when the event occurred
    pub timestamp: i64,
    /// Type of event
    pub event_type: AuditEventType,
    /// Filesystem path that was accessed
    pub path: String,
    /// Operation type
    pub operation: FsOperation,
    /// Process ID that made the request
    pub pid: i64,
    /// Whether the access was allowed
    pub allowed: bool,
    /// Reason for denial (if denied)
    pub reason: Option<String>,
    /// Additional details as JSON
    pub details: Option<serde_json::Value>,
}

/// Filter options for querying audit events.
#[derive(Debug, Clone, Default)]
pub struct AuditEventFilter {
    /// Filter by session ID
    pub session_id: Option<String>,
    /// Filter by event type
    pub event_type: Option<AuditEventType>,
    /// Filter by path prefix
    pub path_prefix: Option<String>,
    /// Filter by operation type
    pub operation: Option<FsOperation>,
    /// Filter for denied events only
    pub denied_only: bool,
    /// Filter by timestamp range (start, inclusive)
    pub timestamp_start: Option<i64>,
    /// Filter by timestamp range (end, inclusive)
    pub timestamp_end: Option<i64>,
    /// Maximum number of results to return
    pub limit: Option<i64>,
    /// Number of results to skip (for pagination)
    pub offset: Option<i64>,
}

/// Statistics about audit events.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuditEventStats {
    /// Total number of events
    pub total_events: i64,
    /// Number of allowed events
    pub allowed_events: i64,
    /// Number of denied events
    pub denied_events: i64,
    /// Most common denied paths (path, count)
    pub top_denied_paths: Vec<(String, i64)>,
}

// =============================================================================
// Audit Event Store
// =============================================================================

/// Database operations for audit events.
///
/// Provides CRUD operations and query methods for AuditEventRecord entities.
/// Audit events capture security-relevant information about sandbox operations.
pub struct AuditEventStore<'a> {
    pool: &'a AnyPool,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> AuditEventStore<'a> {
    /// Create a new AuditEventStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self { pool, tenant }
    }

    /// Create a new audit event and return the created record.
    ///
    /// The audit event is automatically assigned to the tenant from the TenantContext.
    ///
    /// The record is built from the `RETURNING` row rather than by re-selecting
    /// the id. Re-selecting is a read-after-write across a *pool*: the SELECT is
    /// served by whichever connection is free, which on a multi-connection
    /// SQLite pool is frequently not the connection that just inserted. The
    /// insert's implicit write transaction is only committed when its statement
    /// is reset, so the reader could observe the pre-insert snapshot and the
    /// call failed with "Failed to retrieve created audit event" even though the
    /// row was written (an intermittent 500 on every admin API write path, since
    /// each of those records an audit event). Reading the inserted values back
    /// out of the same statement removes the second connection from the picture
    /// entirely.
    pub async fn create(&self, params: &CreateAuditEventParams) -> crate::Result<AuditEventRecord> {
        let details_json = params.details.as_ref().map(serde_json::to_string).transpose()?;
        let org_id = tenant_id_bind_expression(self.pool).await?;
        let details = json_bind_expression(self.pool).await?;
        let sql = format!(
            r#"
            INSERT INTO audit_events (
                org_id, session_id, timestamp, event_type, path, operation, pid,
                allowed, reason, details
            )
            VALUES ({org_id}, ?, ?, ?, ?, ?, ?, ?, ?, {details})
            RETURNING id, session_id, timestamp, event_type, path, operation, pid,
                      CASE WHEN allowed THEN 1 ELSE 0 END AS allowed,
                      reason, CAST(details AS TEXT) AS details,
                      CAST(created_at AS TEXT) AS created_at
            "#
        );
        let sql = portable(self.pool, &sql).await?;
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&params.session_id)
            .bind(params.timestamp)
            .bind(params.event_type.to_string())
            .bind(&params.path)
            .bind(params.operation.to_string())
            .bind(params.pid)
            .bind(params.allowed)
            .bind(&params.reason)
            .bind(&details_json)
            .fetch_one(self.pool)
            .await?;

        Self::map_row(&row)
    }

    /// Insert multiple audit events in a batch (more efficient for bulk inserts).
    ///
    /// All audit events are automatically assigned to the tenant from the TenantContext.
    pub async fn create_batch(&self, events: &[CreateAuditEventParams]) -> crate::Result<usize> {
        let mut count = 0;
        for params in events {
            let details_json = params.details.as_ref().map(serde_json::to_string).transpose()?;
            let org_id = tenant_id_bind_expression(self.pool).await?;
            let details = json_bind_expression(self.pool).await?;
            let sql = format!(
                r#"
                INSERT INTO audit_events (
                    org_id, session_id, timestamp, event_type, path, operation, pid,
                    allowed, reason, details
                )
                VALUES ({org_id}, ?, ?, ?, ?, ?, ?, ?, ?, {details})
                "#
            );
            let sql = portable(self.pool, &sql).await?;
            sqlx::query(&sql)
                .bind(self.tenant.org_id().as_str())
                .bind(&params.session_id)
                .bind(params.timestamp)
                .bind(params.event_type.to_string())
                .bind(&params.path)
                .bind(params.operation.to_string())
                .bind(params.pid)
                .bind(params.allowed)
                .bind(&params.reason)
                .bind(&details_json)
                .execute(self.pool)
                .await?;
            count += 1;
        }

        Ok(count)
    }

    /// Get an audit event by its ID.
    ///
    /// Only returns the audit event if it belongs to the current tenant.
    pub async fn get(&self, id: AuditEventId) -> crate::Result<Option<AuditEventRecord>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT id, session_id, timestamp, event_type, path, operation, pid,
                   CASE WHEN allowed THEN 1 ELSE 0 END AS allowed,
                   reason, CAST(details AS TEXT) AS details,
                   CAST(created_at AS TEXT) AS created_at
            FROM audit_events WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(id.0)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(self.pool)
            .await?;

        match row {
            Some(row) => Ok(Some(Self::map_row(&row)?)),
            None => Ok(None),
        }
    }

    /// List audit events for a session.
    ///
    /// Only returns audit events that belong to the current tenant.
    pub async fn list_by_session(&self, session_id: &str) -> crate::Result<Vec<AuditEventRecord>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT id, session_id, timestamp, event_type, path, operation, pid,
                   CASE WHEN allowed THEN 1 ELSE 0 END AS allowed,
                   reason, CAST(details AS TEXT) AS details,
                   CAST(created_at AS TEXT) AS created_at
            FROM audit_events
            WHERE session_id = ? AND CAST(org_id AS TEXT) = ?
            ORDER BY timestamp DESC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(self.pool)
            .await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        Ok(result)
    }

    /// List audit events with optional filtering.
    ///
    /// Only returns audit events that belong to the current tenant.
    pub async fn list(&self, filter: &AuditEventFilter) -> crate::Result<Vec<AuditEventRecord>> {
        let mut sql = String::from(
            "SELECT id, session_id, timestamp, event_type, path, operation, pid, \
             CASE WHEN allowed THEN 1 ELSE 0 END AS allowed, \
             reason, CAST(details AS TEXT) AS details, \
             CAST(created_at AS TEXT) AS created_at \
             FROM audit_events WHERE CAST(org_id AS TEXT) = ?",
        );

        if filter.session_id.is_some() {
            sql.push_str(" AND session_id = ?");
        }

        if filter.event_type.is_some() {
            sql.push_str(" AND event_type = ?");
        }

        if filter.path_prefix.is_some() {
            sql.push_str(" AND path LIKE ?");
        }

        if filter.operation.is_some() {
            sql.push_str(" AND operation = ?");
        }

        if filter.denied_only {
            sql.push_str(" AND allowed = FALSE");
        }

        if filter.timestamp_start.is_some() {
            sql.push_str(" AND timestamp >= ?");
        }

        if filter.timestamp_end.is_some() {
            sql.push_str(" AND timestamp <= ?");
        }

        sql.push_str(" ORDER BY timestamp DESC");

        // LIMIT/OFFSET cannot use prepared statement parameters (database limitation)
        // Validate explicitly to prevent SQL injection
        if let Some(limit) = filter.limit {
            if !(0..=10000).contains(&limit) {
                return Err(crate::Error::generic("Invalid limit value"));
            }
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        if let Some(offset) = filter.offset {
            if offset < 0 {
                return Err(crate::Error::generic("Invalid offset value"));
            }
            sql.push_str(&format!(" OFFSET {}", offset));
        }

        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql);

        // Bind org_id first
        query = query.bind(self.tenant.org_id().as_str());

        if let Some(ref session_id) = filter.session_id {
            query = query.bind(session_id);
        }

        if let Some(ref event_type) = filter.event_type {
            query = query.bind(event_type.to_string());
        }

        if let Some(ref path_prefix) = filter.path_prefix {
            query = query.bind(format!("{}%", path_prefix));
        }

        if let Some(ref operation) = filter.operation {
            query = query.bind(operation.to_string());
        }

        if let Some(start) = filter.timestamp_start {
            query = query.bind(start);
        }

        if let Some(end) = filter.timestamp_end {
            query = query.bind(end);
        }

        let rows = query.fetch_all(self.pool).await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        Ok(result)
    }

    /// Get statistics about audit events for a session.
    ///
    /// Only includes audit events that belong to the current tenant.
    pub async fn stats_by_session(&self, session_id: &str) -> crate::Result<AuditEventStats> {
        let mut stats = AuditEventStats::default();

        // Count total and allowed/denied events
        let sql = portable(
            self.pool,
            r#"
            SELECT
                COUNT(*) as total,
                SUM(CASE WHEN allowed THEN 1 ELSE 0 END) as allowed,
                SUM(CASE WHEN allowed THEN 0 ELSE 1 END) as denied
            FROM audit_events
            WHERE session_id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_one(self.pool)
            .await?;

        stats.total_events = row.try_get(0)?;
        stats.allowed_events = row.try_get(1)?;
        stats.denied_events = row.try_get(2)?;

        // Get top denied paths
        let sql = portable(
            self.pool,
            r#"
            SELECT path, COUNT(*) as cnt
            FROM audit_events
            WHERE session_id = ? AND allowed = FALSE AND CAST(org_id AS TEXT) = ?
            GROUP BY path
            ORDER BY cnt DESC
            LIMIT 10
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(self.pool)
            .await?;

        for row in rows {
            stats.top_denied_paths.push((row.try_get(0)?, row.try_get(1)?));
        }

        Ok(stats)
    }

    /// Get global statistics about audit events for the current tenant.
    ///
    /// Only includes audit events that belong to the current tenant.
    pub async fn stats(&self) -> crate::Result<AuditEventStats> {
        let mut stats = AuditEventStats::default();

        // Count total and allowed/denied events
        let sql = portable(
            self.pool,
            r#"
            SELECT
                COUNT(*) as total,
                SUM(CASE WHEN allowed THEN 1 ELSE 0 END) as allowed,
                SUM(CASE WHEN allowed THEN 0 ELSE 1 END) as denied
            FROM audit_events
            WHERE CAST(org_id AS TEXT) = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_one(self.pool)
            .await?;

        stats.total_events = row.try_get(0)?;
        stats.allowed_events = row.try_get(1)?;
        stats.denied_events = row.try_get(2)?;

        // Get top denied paths
        let sql = portable(
            self.pool,
            r#"
            SELECT path, COUNT(*) as cnt
            FROM audit_events
            WHERE allowed = FALSE AND CAST(org_id AS TEXT) = ?
            GROUP BY path
            ORDER BY cnt DESC
            LIMIT 10
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(self.pool)
            .await?;

        for row in rows {
            stats.top_denied_paths.push((row.try_get(0)?, row.try_get(1)?));
        }

        Ok(stats)
    }

    /// Delete all audit events for a session.
    ///
    /// Only deletes audit events that belong to the current tenant.
    pub async fn delete_by_session(&self, session_id: &str) -> crate::Result<usize> {
        let sql = portable(
            self.pool,
            "DELETE FROM audit_events \
             WHERE session_id = ? AND CAST(org_id AS TEXT) = ?",
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(session_id)
            .bind(self.tenant.org_id().as_str())
            .execute(self.pool)
            .await?;
        Ok(result.rows_affected() as usize)
    }

    /// Delete audit events older than a given timestamp.
    ///
    /// This is useful for implementing retention policies.
    /// Only deletes audit events that belong to the current tenant.
    pub async fn delete_older_than(&self, timestamp: i64) -> crate::Result<usize> {
        let sql = portable(
            self.pool,
            "DELETE FROM audit_events \
             WHERE timestamp < ? AND CAST(org_id AS TEXT) = ?",
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(timestamp)
            .bind(self.tenant.org_id().as_str())
            .execute(self.pool)
            .await?;
        Ok(result.rows_affected() as usize)
    }

    /// Helper function to map a database row to an AuditEventRecord.
    ///
    /// Expected column order:
    /// id, session_id, timestamp, event_type, path, operation, pid,
    /// allowed, reason, details, created_at
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<AuditEventRecord> {
        let event_type_str: String = row.try_get(3)?;
        let operation_str: String = row.try_get(5)?;
        let details_str: Option<String> = row.try_get(9)?;

        Ok(AuditEventRecord {
            id: AuditEventId(row.try_get(0)?),
            session_id: row.try_get(1)?,
            timestamp: row.try_get(2)?,
            event_type: AuditEventType::from_str(&event_type_str).unwrap(),
            path: row.try_get(4)?,
            operation: FsOperation::from_str(&operation_str).unwrap(),
            pid: row.try_get(6)?,
            allowed: {
                let allowed_val: i64 = row.try_get(7)?;
                allowed_val != 0
            },
            reason: row.try_get(8)?,
            details: details_str.and_then(|s| serde_json::from_str(&s).ok()),
            created_at: row.try_get(10)?,
        })
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, TeamId, TenantContext, TenantId};
    use std::io::Write;
    use std::path::PathBuf;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-local-db-test-logs");
            std::fs::create_dir_all(&dir).expect("create test log dir");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("create test log file");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        }

        fn display(&self) -> std::path::Display<'_> {
            self.path.display()
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    /// Helper to create an in-memory database for testing.
    async fn setup_test_db() -> Database {
        Database::open_in_memory().await.expect("Failed to create in-memory database")
    }

    fn projection_test_layer4_params(
        suffix: &str,
        mode: &str,
    ) -> RecordLayer4BranchStartingPointArtifactParams {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointArtifactKind,
            StartingPointExecutionEnvironment, StartingPointExecutionEnvironmentKind,
        };

        RecordLayer4BranchStartingPointArtifactParams {
            repo_url: "https://example.invalid/provenance-projection.git".to_string(),
            resolved_source_commit: format!("commit-{suffix}"),
            source_ref: Some("refs/heads/dev".to_string()),
            recipe_cache_key: format!("recipe-{suffix}"),
            recipe_name: "projection-test".to_string(),
            mode: mode.to_string(),
            parent_artifact_identity: "sp-artifact-sha256-layer3-parent".to_string(),
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            provider: "qemu".to_string(),
            provider_reference: format!("ah-projection-{suffix}"),
            provider_metadata: std::collections::BTreeMap::from([(
                "targetWorkspaceIdentity".to_string(),
                "/workspace".to_string(),
            )]),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalVm,
                name: "qemu".to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            size_bytes: 30_000,
            actual_size_bytes: Some(18_000),
            logical_size_bytes: Some(30_000),
            build_duration: std::time::Duration::from_millis(2_500),
            created_at: chrono::DateTime::parse_from_rfc3339("2026-08-31T12:00:00Z")
                .expect("valid timestamp")
                .with_timezone(&chrono::Utc),
        }
    }

    #[tokio::test]
    async fn layer4_provenance_projection_is_narrow_idempotent_and_fails_closed_on_tampering() {
        let mut log = TestLog::new("layer4-provenance-projection-boundary");
        let source_db = setup_test_db().await;
        let target_db = setup_test_db().await;
        let tenant = TenantContext::default();
        let source_store = StartingPointStore::for_database(&source_db, &tenant);
        let target_store = StartingPointStore::for_database(&target_db, &tenant);

        let selected = source_store
            .record_layer4_branch_starting_point_artifact(&projection_test_layer4_params(
                "selected", "clean",
            ))
            .await
            .expect("record selected canonical Layer-4 artifact");
        let unrelated = source_store
            .record_layer4_branch_starting_point_artifact(&projection_test_layer4_params(
                "unrelated",
                "clean",
            ))
            .await
            .expect("record unrelated canonical Layer-4 artifact");
        source_store
            .record_usage(&selected.id)
            .await
            .expect("record mutable source usage");
        let mut selected = source_store
            .get(&selected.id)
            .await
            .expect("read selected source record")
            .expect("selected source record exists");
        selected.working_copy_patch = Some(b"private dirty workspace bytes".to_vec());

        let projected = target_store
            .project_layer4_image_provenance(&selected)
            .await
            .expect("project validated provenance");
        let repeated = target_store
            .project_layer4_image_provenance(&selected)
            .await
            .expect("repeat projection idempotently");
        log.record(format!(
            "selected={} identity={:?} unrelated={} projected={}",
            selected.id, selected.artifact_identity, unrelated.id, projected.id
        ));

        assert_eq!(projected.id, selected.id, "log={}", log.display());
        assert_eq!(repeated.id, selected.id, "log={}", log.display());
        assert_eq!(projected.use_count, 0, "log={}", log.display());
        assert_eq!(
            projected.artifact_use_count,
            Some(0),
            "log={}",
            log.display()
        );
        assert!(projected.last_used_at.is_none(), "log={}", log.display());
        assert!(
            projected.artifact_last_used_at.is_none(),
            "log={}",
            log.display()
        );
        assert!(
            projected.working_copy_patch.is_none(),
            "log={}",
            log.display()
        );
        projected.parse_persisted_backing().unwrap_or_else(|error| {
            panic!(
                "projected record must remain canonical: {error}; log={}",
                log.display()
            )
        });

        let target_records = target_store
            .list_by_repo(&selected.repo_url)
            .await
            .expect("list private target records");
        assert_eq!(
            target_records.iter().map(|record| record.id.as_str()).collect::<Vec<_>>(),
            vec![selected.id.as_str()],
            "projection must not copy unrelated parent-store rows; log={}",
            log.display()
        );

        let mut tampered = selected.clone();
        tampered.artifact_identity = Some("sp-artifact-sha256-forged".to_string());
        let tamper_error = target_store
            .project_layer4_image_provenance(&tampered)
            .await
            .expect_err("tampered indexed identity must fail closed");
        log.record(format!("tamper rejected: {tamper_error}"));
        assert!(
            tamper_error.to_string().contains("inconsistent image artifact identity"),
            "unexpected tamper error: {tamper_error}; log={}",
            log.display()
        );

        let mut tampered_id = selected.clone();
        tampered_id.id = "sp-artifact-sha256-forged-record-id".to_string();
        let tampered_id_error = target_store
            .project_layer4_image_provenance(&tampered_id)
            .await
            .expect_err("tampered record ID must fail closed");
        log.record(format!("record ID tamper rejected: {tampered_id_error}"));
        assert!(
            tampered_id_error
                .to_string()
                .contains("record ID does not match canonical artifact"),
            "unexpected record-ID tamper error: {tampered_id_error}; log={}",
            log.display()
        );

        let mut tampered_commit = selected.clone();
        tampered_commit.base_commit = "forged-source-commit".to_string();
        let tampered_commit_error = target_store
            .project_layer4_image_provenance(&tampered_commit)
            .await
            .expect_err("tampered base commit must fail closed");
        log.record(format!(
            "base commit tamper rejected: {tampered_commit_error}"
        ));
        assert!(
            tampered_commit_error
                .to_string()
                .contains("base commit does not match canonical artifact provenance"),
            "unexpected base-commit tamper error: {tampered_commit_error}; log={}",
            log.display()
        );
        assert_eq!(
            target_store
                .list_by_repo(&selected.repo_url)
                .await
                .expect("re-list private target records")
                .len(),
            1,
            "failed projection must not mutate the private store; log={}",
            log.display()
        );
    }

    /// Helper to create and insert a minimal TaskRecord for testing.
    /// This is needed for tests that create feedback requests with task_id references,
    /// since feedback_requests.task_id has a foreign key constraint to tasks.id.
    async fn insert_test_task(db: &Database, id: &str) {
        let tenant_ctx = TenantContext::default();
        let task_store = super::TaskStore::new(db.pool(), &tenant_ctx);
        task_store
            .create(&CreateTaskParams {
                id: Some(TaskId(id.to_string())),
                prompt: format!("Test prompt for task {}", id),
                workspace_path: Some("/test/workspace".to_string()),
                created_by_user_id: None,
            })
            .await
            .expect("Failed to insert test task");
    }

    #[tokio::test]
    async fn task_status_compare_and_set_preserves_intervening_terminal_status() {
        let mut log = TestLog::new("task-status-compare-and-set");
        let db = Database::open_in_memory().await.unwrap();
        insert_test_task(&db, "cas").await;
        let tenant = TenantContext::default();
        let store = TaskStore::new(db.pool(), &tenant);
        let id = TaskId("cas".into());
        let observed = store.get(&id).await.unwrap().unwrap().status;
        assert!(store.compare_and_set_status(&id, &observed, "failed").await.unwrap());
        assert!(!store.compare_and_set_status(&id, &observed, "completed").await.unwrap());
        assert_eq!(store.get(&id).await.unwrap().unwrap().status, "failed");
        log.record("stale terminal reconciliation did not overwrite operator outcome");
    }

    /// `department_keys` maps a team-owned task to its team's slug and leaves
    /// an org-level task out, so a spend dispatch keys the department by the
    /// `[spend.departments.<slug>]` name rather than by the team's id.
    #[tokio::test]
    async fn task_department_keys_map_team_owned_tasks_to_their_team_slug() {
        let mut log = TestLog::new("task-department-keys");
        let db = Database::open_in_memory().await.unwrap();
        insert_test_task(&db, "team-task").await;
        insert_test_task(&db, "org-task").await;
        let tenant = TenantContext::default();
        let team = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')",
        )
        .bind(team)
        .bind(tenant.org_id().as_str())
        .bind("Platform Engineering")
        .bind("platform-engineering")
        .execute(db.pool())
        .await
        .expect("insert the team");
        sqlx::query("UPDATE tasks SET team_id = ? WHERE id = ?")
            .bind(team)
            .bind("team-task")
            .execute(db.pool())
            .await
            .expect("assign the task to the team");
        log.record("one team-owned task and one org-level task");

        let keys = TaskStore::new(db.pool(), &tenant).department_keys().await.unwrap();
        assert_eq!(
            keys,
            HashMap::from([("team-task".to_string(), "platform-engineering".to_string())]),
            "the team-owned task maps to its team's slug; the org-level task is absent"
        );
    }

    /// `publish_terminal_status` reads the row's `started_at` before it
    /// writes, so it must take the SQLite writer first
    /// (`specs/State-Persistence.md`, "A transaction that will write must
    /// write first"). A concurrent writer that commits while the publication
    /// waits must not fail it with `SQLITE_BUSY_SNAPSHOT`.
    #[tokio::test]
    async fn publish_terminal_status_waits_for_a_concurrent_sqlite_writer() {
        let mut log = TestLog::new("publish-terminal-status-sqlite-writer-race");
        let temp = tempfile::tempdir().expect("create SQLite test directory");
        let database_url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 2,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database");
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);
        store
            .insert(&SessionRecord::new(
                "session-terminal-writer-race",
                "running",
                "2026-12-12T06:00:00Z",
            ))
            .await
            .expect("insert the running session");

        let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("acquire SQLite writer lock");
        sqlx::query("UPDATE sessions SET status = status WHERE id = ?")
            .bind("session-terminal-writer-race")
            .execute(&mut *blocker)
            .await
            .expect("stage a concurrent write");
        log.record("held a WAL writer transaction while the publication started");

        let publish = store.publish_terminal_status(
            "session-terminal-writer-race",
            "interrupted",
            "2026-12-12T07:00:00Z",
        );
        let release_writer = async {
            // A read-first publication takes its snapshot now and fails at
            // once when it tries to write after this commit.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            sqlx::query("COMMIT")
                .execute(&mut *blocker)
                .await
                .expect("commit the concurrent writer");
        };
        let (published, ()) = tokio::join!(publish, release_writer);
        let published = published.expect("a write-first publication waits for the active writer");
        log.record("publish_terminal_status completed after the concurrent writer committed");

        assert!(published, "the running row is published interrupted");
        let row = store
            .get("session-terminal-writer-race")
            .await
            .expect("read the row")
            .expect("the row exists");
        assert_eq!(row.status, "interrupted");
        assert_eq!(row.ended_at.as_deref(), Some("2026-12-12T07:00:00Z"));
    }

    #[tokio::test]
    async fn task_store_update_does_not_promote_a_stale_sqlite_read_snapshot() {
        let mut log = TestLog::new("task-store-update-sqlite-writer-race");
        let temp = tempfile::tempdir().expect("create SQLite test directory");
        let database_url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 2,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database");
        let tenant = TenantContext::default();
        let store = TaskStore::new(db.pool(), &tenant);
        let task_id = TaskId("task-update-sqlite-writer-race".to_string());
        store
            .create(&CreateTaskParams {
                id: Some(task_id.clone()),
                prompt: "original prompt".to_string(),
                workspace_path: Some("/workspace/original".to_string()),
                created_by_user_id: None,
            })
            .await
            .expect("create task fixture");

        let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("acquire SQLite writer lock");
        sqlx::query("UPDATE tasks SET prompt = ? WHERE id = ?")
            .bind("concurrent writer committed")
            .bind(&task_id.0)
            .execute(&mut *blocker)
            .await
            .expect("stage concurrent task update");
        log.record("held a WAL writer transaction while TaskStore::update started");

        let update_params = UpdateTaskParams {
            status: Some("running".to_string()),
            workspace_path: None,
        };
        let update = store.update(&task_id, &update_params);
        let release_writer = async {
            // The old implementation completed a SELECT and then attempted to
            // promote that stale read snapshot while this writer was active.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            sqlx::query("COMMIT")
                .execute(&mut *blocker)
                .await
                .expect("commit concurrent writer");
        };
        let (updated, ()) = tokio::join!(update, release_writer);
        let updated = updated.expect("write-first task update must wait for the active writer");
        log.record("TaskStore::update completed after the concurrent writer committed");

        assert_eq!(updated.status, "running");
        assert_eq!(updated.prompt, "concurrent writer committed");
        assert_eq!(
            updated.workspace_path.as_deref(),
            Some("/workspace/original")
        );
    }

    #[tokio::test]
    async fn task_launch_params_list_by_sessions_is_tenant_scoped() {
        let mut log = TestLog::new("task-launch-params-list-by-sessions");
        let db = setup_test_db().await;
        let tenant_a = TenantContext::default();
        let tenant_b =
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());
        let store_a = TaskLaunchParamsStore::new(db.pool(), &tenant_a);
        let store_b = TaskLaunchParamsStore::new(db.pool(), &tenant_b);
        test_insert_minimal_session_row(db.pool(), "session-a", tenant_a.org_id().as_str())
            .await
            .expect("insert tenant a session");
        test_insert_minimal_session_row(db.pool(), "session-b", tenant_b.org_id().as_str())
            .await
            .expect("insert tenant b session");

        let record_a = TaskLaunchParamsRecord {
            id: 0,
            session_id: "session-a".to_string(),
            prompt: "tenant a prompt".to_string(),
            repo_url: Some("https://example.invalid/a.git".to_string()),
            branch: Some("main".to_string()),
            commit: None,
            delivery: None,
            instances: Some(1),
            labels: None,
            browser_automation: 0,
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        };
        let record_b = TaskLaunchParamsRecord {
            session_id: "session-b".to_string(),
            prompt: "tenant b prompt".to_string(),
            ..record_a.clone()
        };
        store_a.insert(&record_a).await.expect("insert tenant a params");
        store_b.insert(&record_b).await.expect("insert tenant b params");
        log.record("inserted task launch params for two tenants");

        let found = store_a
            .list_by_sessions(&["session-a".to_string(), "session-b".to_string()])
            .await
            .expect("bulk lookup");

        assert_eq!(found.len(), 1);
        assert_eq!(
            found.get("session-a").map(|record| record.prompt.as_str()),
            Some("tenant a prompt")
        );
        assert!(!found.contains_key("session-b"));
    }

    #[tokio::test]
    async fn task_store_session_ids_by_task_groups_ids_for_tenant() {
        let mut log = TestLog::new("task-store-session-ids-by-task");
        let db = setup_test_db().await;
        let tenant_a = TenantContext::default();
        let tenant_b =
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());
        let store_a = TaskStore::new(db.pool(), &tenant_a);
        let store_b = TaskStore::new(db.pool(), &tenant_b);

        for (store, task_id) in [
            (&store_a, "task-a"),
            (&store_a, "task-a-secondary"),
            (&store_b, "task-b"),
        ] {
            store
                .create(&CreateTaskParams {
                    id: Some(TaskId(task_id.to_string())),
                    prompt: format!("prompt for {task_id}"),
                    workspace_path: Some("/test/workspace".to_string()),
                    created_by_user_id: None,
                })
                .await
                .expect("create task");
        }

        for (session_id, org_id, task_id) in [
            ("session-a-2", tenant_a.org_id().as_str(), Some("task-a")),
            ("session-a-1", tenant_a.org_id().as_str(), Some("task-a")),
            (
                "session-a-secondary",
                tenant_a.org_id().as_str(),
                Some("task-a-secondary"),
            ),
            ("session-a-unlinked", tenant_a.org_id().as_str(), None),
            ("session-b-1", tenant_b.org_id().as_str(), Some("task-b")),
        ] {
            test_insert_minimal_session_row(db.pool(), session_id, org_id)
                .await
                .expect("insert session row");
            if let Some(task_id) = task_id {
                let started_at = match session_id {
                    "session-a-2" => "2026-07-05T01:00:00.000Z",
                    "session-a-1" => "2026-07-05T02:00:00.000Z",
                    _ => "2026-07-05T03:00:00.000Z",
                };
                sqlx::query("UPDATE sessions SET task_id = ?, started_at = ? WHERE id = ?")
                    .bind(task_id)
                    .bind(started_at)
                    .bind(session_id)
                    .execute(db.pool())
                    .await
                    .expect("attach session to task");
            }
        }
        log.record("inserted task-linked sessions across tenants");

        let tenant_a_ids = store_a.session_ids_by_task().await.expect("tenant a grouped ids");
        let tenant_b_ids = store_b.session_ids_by_task().await.expect("tenant b grouped ids");
        let tenant_a_records = store_a
            .session_records_by_task()
            .await
            .expect("tenant a grouped lifecycle rows");

        assert_eq!(
            tenant_a_ids.get("task-a").map(Vec::as_slice),
            Some(&["session-a-1".to_string(), "session-a-2".to_string()][..])
        );
        assert_eq!(
            tenant_a_ids.get("task-a-secondary").map(Vec::as_slice),
            Some(&["session-a-secondary".to_string()][..])
        );
        assert!(!tenant_a_ids.contains_key("task-b"));
        assert!(!tenant_a_ids.values().flatten().any(|id| id == "session-a-unlinked"));
        assert_eq!(
            tenant_b_ids.get("task-b").map(Vec::as_slice),
            Some(&["session-b-1".to_string()][..])
        );
        assert!(!tenant_b_ids.contains_key("task-a"));
        assert_eq!(
            tenant_a_records
                .get("task-a")
                .expect("task-a lifecycle rows")
                .iter()
                .map(|record| (record.id.as_str(), record.status.as_str()))
                .collect::<Vec<_>>(),
            vec![("session-a-1", "running"), ("session-a-2", "running")],
            "the one batch query must carry lifecycle status as well as IDs"
        );
        assert!(!tenant_a_records.contains_key("task-b"));
    }

    #[tokio::test]
    async fn durable_session_event_batch_groups_streams_without_cross_session_rows() {
        let mut log = TestLog::new("session-event-batch-grouping");
        let db = setup_test_db().await;
        let events = crate::SessionEventStore::new(db.pool());
        for (session_id, payload) in [
            ("session-0000", "{\"boundary\":0}"),
            ("session-0499", "{\"boundary\":499}"),
            ("session-0500", "{\"boundary\":500}"),
            ("session-1001", "{\"boundary\":1001}"),
        ] {
            events
                .append(session_id, "status", Some(payload))
                .await
                .expect("append chunk-boundary event");
        }
        events
            .append("session-0000", "status", Some("{\"boundary\":0,\"seq\":2}"))
            .await
            .expect("append second event for repeated session ID");
        events
            .append("session-unrequested", "status", None)
            .await
            .expect("append unrequested event");

        let mut requested_ids =
            (0..1_002).map(|index| format!("session-{index:04}")).collect::<Vec<_>>();
        // Without pre-chunk deduplication, this repeated ID lands in a later
        // query and appends the same durable stream a second time.
        requested_ids.push("session-0000".to_string());
        let grouped = events.read_all_for_sessions(&requested_ids).await.expect("batch event read");
        log.record(format!(
            "batch keys: {:?}",
            grouped.keys().collect::<Vec<_>>()
        ));

        assert_eq!(
            grouped["session-0000"].iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        for session_id in ["session-0499", "session-0500", "session-1001"] {
            assert_eq!(
                grouped[session_id].len(),
                1,
                "each SQL chunk boundary stream must be returned exactly once"
            );
        }
        assert!(!grouped.contains_key("session-unrequested"));
    }

    /// A session and its launch parameters (which carry its labels) are
    /// recorded together or not at all: an executor polling for queued
    /// sessions must never find one without its labels.
    #[tokio::test]
    async fn a_session_is_recorded_together_with_its_launch_parameters() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        let params_store = TaskLaunchParamsStore::new(db.pool(), &tenant_ctx);
        test_insert_minimal_session_row(
            db.pool(),
            "template-session",
            tenant_ctx.org_id().as_str(),
        )
        .await
        .expect("insert template session");
        let mut record = session_store
            .get("template-session")
            .await
            .expect("read template session")
            .expect("template session exists");
        record.id = "labelled-session".to_string();
        let params = TaskLaunchParamsRecord {
            id: 0,
            session_id: "labelled-session".to_string(),
            prompt: "run the operation".to_string(),
            repo_url: None,
            branch: None,
            commit: None,
            delivery: None,
            instances: None,
            labels: Some(r#"{"sdk.execution":"script"}"#.to_string()),
            browser_automation: 0,
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        };

        // Parameters naming another session are refused, and nothing is
        // recorded.
        let mismatched = TaskLaunchParamsRecord {
            session_id: "some-other-session".to_string(),
            ..params.clone()
        };
        assert!(session_store.insert_with_launch_params(&record, &mismatched).await.is_err());
        assert!(session_store.get("labelled-session").await.unwrap().is_none());

        session_store
            .insert_with_launch_params(&record, &params)
            .await
            .expect("record the session with its launch parameters");
        assert!(session_store.get("labelled-session").await.unwrap().is_some());
        let stored = params_store
            .get_by_session("labelled-session")
            .await
            .unwrap()
            .expect("the launch parameters are recorded with the session");
        assert_eq!(stored.labels, params.labels);
    }

    #[tokio::test]
    async fn test_ni_od5_mark_running_sessions_interrupted_reconciles_only_running_rows() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        let org_id = tenant_ctx.org_id().as_str();

        test_insert_minimal_session_row(db.pool(), "stale-running-session", org_id)
            .await
            .expect("insert stale running session");
        test_insert_minimal_session_row(db.pool(), "already-stopped-session", org_id)
            .await
            .expect("insert already stopped session");
        session_store
            .update_status(
                "already-stopped-session",
                "stopped",
                Some("2026-06-01T00:00:00Z"),
            )
            .await
            .expect("mark control session stopped");

        let marked = session_store
            .mark_running_sessions_interrupted("2026-06-17T05:00:00Z")
            .await
            .expect("mark running sessions interrupted");

        assert_eq!(marked, 1);

        // A row a previous daemon left running lost its execution; nobody
        // decided it stops (NI-OD5).
        let stale = session_store
            .get("stale-running-session")
            .await
            .expect("get stale session")
            .expect("stale session exists");
        assert_eq!(stale.status, "interrupted");
        assert_eq!(stale.ended_at.as_deref(), Some("2026-06-17T05:00:00Z"));

        let already_stopped = session_store
            .get("already-stopped-session")
            .await
            .expect("get stopped session")
            .expect("stopped session exists");
        assert_eq!(already_stopped.status, "stopped");
        assert_eq!(
            already_stopped.ended_at.as_deref(),
            Some("2026-06-01T00:00:00Z")
        );
    }

    /// The ids answered are exactly the rows stopped, so the daemon's startup
    /// can log each one.
    #[tokio::test]
    async fn mark_running_sessions_interrupted_returning_ids_names_the_rows_it_stopped() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        let org_id = tenant_ctx.org_id().as_str();
        for id in ["stale-b", "stale-a", "ended"] {
            test_insert_minimal_session_row(db.pool(), id, org_id)
                .await
                .expect("insert a session row");
        }
        session_store
            .update_status("ended", "completed", Some("2026-06-01T00:00:00Z"))
            .await
            .expect("end one session");

        let stopped = session_store
            .mark_running_sessions_interrupted_returning_ids("2026-06-17T05:00:00Z")
            .await
            .expect("mark running sessions stopped");
        assert_eq!(stopped, vec!["stale-a".to_string(), "stale-b".to_string()]);
        assert!(
            session_store
                .mark_running_sessions_interrupted_returning_ids("2026-06-17T06:00:00Z")
                .await
                .expect("a second pass")
                .is_empty()
        );
    }

    async fn set_started_at(pool: &AnyPool, id: &str, started_at: &str) {
        sqlx::query("UPDATE sessions SET started_at = ? WHERE id = ?")
            .bind(started_at)
            .bind(id)
            .execute(pool)
            .await
            .expect("set started_at");
    }

    async fn status_and_end(store: &SessionStore, id: &str) -> (String, Option<String>) {
        let row = store.get(id).await.expect("read").expect("the row");
        (row.status, row.ended_at)
    }

    /// G7 (high-mem-server, 2026-12-04, session 32025c03): the start-up
    /// reconciliation began at 09:19:19Z and interrupted a session started at
    /// 09:19:57Z, writing an end before its start. A row that started after
    /// the reconciliation began is not one a previous daemon left: it stays
    /// `running`, while the rows that started before it are interrupted.
    /// Offsets differ (`Z` and `+00:00`), as the daemon's writers do.
    #[tokio::test]
    async fn the_start_up_marking_leaves_running_a_session_started_after_it_began() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant_ctx);
        let org_id = tenant_ctx.org_id().as_str();
        for (id, started_at) in [
            ("left-by-the-previous-daemon", "2026-12-04T08:00:00Z"),
            (
                "started-during-the-reconciliation",
                "2026-12-04T09:19:57.123+00:00",
            ),
        ] {
            test_insert_minimal_session_row(db.pool(), id, org_id).await.expect("insert");
            set_started_at(db.pool(), id, started_at).await;
        }
        let began = "2026-12-04T09:19:19.000000+00:00";
        // Both spared-empty and spared-non-empty calls take the same path.
        for spared in [HashSet::new(), HashSet::from(["unrelated".to_string()])] {
            let interrupted = store
                .mark_running_sessions_interrupted_except(began, &spared)
                .await
                .expect("mark");
            assert!(
                !interrupted.contains(&"started-during-the-reconciliation".to_string()),
                "{interrupted:?}"
            );
        }
        assert_eq!(
            status_and_end(&store, "left-by-the-previous-daemon").await,
            ("interrupted".to_string(), Some(began.to_string()))
        );
        assert_eq!(
            status_and_end(&store, "started-during-the-reconciliation").await,
            ("running".to_string(), None)
        );
    }

    /// G7: no terminal publication writes an end before the row's start; the
    /// start is written instead. An end after the start is written as given.
    #[tokio::test]
    async fn a_terminal_publication_never_writes_an_end_before_the_start() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant_ctx);
        let org_id = tenant_ctx.org_id().as_str();
        let started = "2026-12-04T09:19:57.000Z";
        for id in ["early-end", "late-end"] {
            test_insert_minimal_session_row(db.pool(), id, org_id).await.expect("insert");
            set_started_at(db.pool(), id, started).await;
        }
        assert!(
            store
                .publish_terminal_status("early-end", "interrupted", "2026-12-04T09:19:19+00:00")
                .await
                .expect("publish")
        );
        assert_eq!(
            status_and_end(&store, "early-end").await,
            ("interrupted".to_string(), Some(started.to_string()))
        );
        assert!(
            store
                .publish_terminal_status("late-end", "completed", "2026-12-04T10:00:00+00:00")
                .await
                .expect("publish")
        );
        assert_eq!(
            status_and_end(&store, "late-end").await,
            (
                "completed".to_string(),
                Some("2026-12-04T10:00:00+00:00".to_string())
            )
        );
    }

    /// G7's repair: an `interrupted` row whose end precedes its start (written
    /// by a reconciliation before the fix) is made `running` with no end, so
    /// the start-up judges it again; an `interrupted` row ended after its
    /// start, and a `completed` row, are left as they are.
    #[tokio::test]
    async fn rows_interrupted_before_they_started_are_reopened() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant_ctx);
        let org_id = tenant_ctx.org_id().as_str();
        let started = "2026-12-04T09:19:57Z";
        for (id, status, ended) in [
            ("g7-row", "interrupted", "2026-12-04T09:19:19+00:00"),
            (
                "truly-interrupted",
                "interrupted",
                "2026-12-04T10:00:00+00:00",
            ),
            ("completed-oddly", "completed", "2026-12-04T09:00:00+00:00"),
        ] {
            test_insert_minimal_session_row(db.pool(), id, org_id).await.expect("insert");
            set_started_at(db.pool(), id, started).await;
            store.update_status(id, status, Some(ended)).await.expect("status");
        }
        assert_eq!(
            store.reopen_sessions_interrupted_before_they_started().await.expect("reopen"),
            vec!["g7-row".to_string()]
        );
        assert_eq!(
            status_and_end(&store, "g7-row").await,
            ("running".to_string(), None)
        );
        assert_eq!(
            status_and_end(&store, "truly-interrupted").await.0,
            "interrupted".to_string()
        );
        assert_eq!(
            status_and_end(&store, "completed-oddly").await.0,
            "completed".to_string()
        );
        assert!(
            store
                .reopen_sessions_interrupted_before_they_started()
                .await
                .expect("a second pass")
                .is_empty()
        );
    }

    /// NI-M7 (1): an `interrupted` published over a row reading `stopping`
    /// (an operator's stop in progress, whose `SIGTERM` the recorder or
    /// launch read as a lost execution) is written `stopped`; over a
    /// `running` row it stays `interrupted`; an outcome over `stopping` is
    /// written as it is; a row another owner already ended is left.
    ///
    /// @tag session-lifecycle
    /// @tag unit
    /// @spec specs/Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12
    #[tokio::test]
    async fn test_ni_m7_1_an_interrupted_publication_keeps_a_stop_in_progress() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant_ctx);
        let org_id = tenant_ctx.org_id().as_str();
        let ended = "2026-11-12T00:00:00Z";
        for (id, row, published, expected) in [
            (
                "stop-in-progress",
                "stopping",
                "interrupted",
                Some("stopped"),
            ),
            ("lost", "running", "interrupted", Some("interrupted")),
            (
                "completed-while-stopping",
                "stopping",
                "completed",
                Some("completed"),
            ),
            ("already-stopped", "stopped", "interrupted", None),
            ("already-cancelled", "cancelled", "interrupted", None),
        ] {
            test_insert_minimal_session_row(db.pool(), id, org_id).await.unwrap();
            // Started before the end published below, as every real session
            // is: an end before the start is never written (the store writes
            // the start instead, `specs/Auto-Daemonization.md` § Adoption).
            set_started_at(db.pool(), id, "2026-11-11T00:00:00Z").await;
            store.update_status(id, row, None).await.unwrap();
            let written =
                store.publish_terminal_status_returning(id, published, ended).await.unwrap();
            assert_eq!(written.as_deref(), expected, "{published} over {row}");
            let stored = store.get(id).await.unwrap().unwrap();
            assert_eq!(
                stored.status,
                expected.unwrap_or(row),
                "{published} over {row}: the row"
            );
            assert_eq!(
                stored.ended_at.as_deref(),
                expected.map(|_| ended),
                "{published} over {row}: the end"
            );
        }
    }

    /// The daemon's start spares the rows whose live recorder it may still
    /// adopt; a spared session revived later is `running` with no end, and a
    /// row that was not interrupted (or `stopped` by a daemon before NI-OD5)
    /// is never revived.
    #[tokio::test]
    async fn test_ni_od5_spared_running_rows_are_left_and_an_interrupted_row_can_be_revived() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant_ctx);
        let org_id = tenant_ctx.org_id().as_str();
        for id in ["adoptable", "abandoned", "finished"] {
            test_insert_minimal_session_row(db.pool(), id, org_id).await.unwrap();
            // Started before the reconciliation below began, as a row a
            // previous daemon left is.
            set_started_at(db.pool(), id, "2026-06-01T00:00:00Z").await;
        }
        store
            .update_status("finished", "completed", Some("2026-06-01T00:00:00Z"))
            .await
            .unwrap();

        let spared = std::collections::HashSet::from(["adoptable".to_string()]);
        let stopped = store
            .mark_running_sessions_interrupted_except("2026-06-17T05:00:00Z", &spared)
            .await
            .unwrap();
        assert_eq!(stopped, vec!["abandoned".to_string()]);
        assert_eq!(
            store.get("adoptable").await.unwrap().unwrap().status,
            "running"
        );
        let abandoned = store.get("abandoned").await.unwrap().unwrap();
        assert_eq!(abandoned.status, "interrupted");
        assert_eq!(abandoned.ended_at.as_deref(), Some("2026-06-17T05:00:00Z"));
        // Interrupted is final for the store's terminal publication: a later
        // stop or outcome published by another lifecycle owner leaves it.
        assert!(
            !store
                .publish_terminal_status("abandoned", "failed", "2026-06-17T06:00:00Z")
                .await
                .unwrap()
        );

        assert!(store.revive_interrupted_session("abandoned").await.unwrap());
        let revived = store.get("abandoned").await.unwrap().unwrap();
        assert_eq!(revived.status, "running");
        assert_eq!(revived.ended_at, None);
        // A row a daemon before NI-OD5 stopped at its start revives too.
        store
            .update_status("abandoned", "stopped", Some("2026-06-17T05:00:00Z"))
            .await
            .unwrap();
        assert!(store.revive_interrupted_session("abandoned").await.unwrap());
        assert!(!store.revive_interrupted_session("finished").await.unwrap());
        assert!(!store.revive_interrupted_session("adoptable").await.unwrap());
        assert_eq!(
            store.get("finished").await.unwrap().unwrap().status,
            "completed"
        );
    }

    /// A lifecycle write carrying a row read before the agent acknowledged its
    /// model must not revert that model to the launch placeholder. Observed
    /// as `ah session show` reporting `"model":"default"` after the daemon had
    /// persisted the acknowledged model, whenever a status transition landed
    /// after the acknowledgement.
    #[tokio::test]
    async fn lifecycle_update_keeps_an_acknowledged_model() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        test_insert_minimal_session_row(
            db.pool(),
            "acknowledged-model",
            tenant_ctx.org_id().as_str(),
        )
        .await
        .expect("insert session");
        let launch =
            r#"{"agent":{"software":"claude","version":"latest"},"model":"default","count":1}"#;
        session_store
            .update_agent_config("acknowledged-model", launch)
            .await
            .expect("record launch config");
        let mut stale = session_store
            .get("acknowledged-model")
            .await
            .expect("get session")
            .expect("session exists");

        session_store
            .update_selected_model("acknowledged-model", "fable")
            .await
            .expect("persist acknowledged model");
        stale.status = "failed".to_string();
        session_store.update(&stale).await.expect("lifecycle update");

        let row = session_store
            .get("acknowledged-model")
            .await
            .expect("get session")
            .expect("session exists");
        assert_eq!(row.status, "failed");
        let config: serde_json::Value =
            serde_json::from_str(row.agent_config.as_deref().unwrap()).unwrap();
        assert_eq!(config["model"], "fable", "{config}");
        assert_eq!(config["count"], 1, "launch identity is retained: {config}");
    }

    /// `update_runtime_config` replaces the runtime configuration alone: the
    /// status and the agent configuration stay as they were.
    #[tokio::test]
    async fn update_runtime_config_changes_only_the_runtime_config() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        test_insert_minimal_session_row(db.pool(), "runtime-only", tenant_ctx.org_id().as_str())
            .await
            .expect("insert session");
        let agent = r#"{"agent":{"software":"claude","version":"1.2.3"},"model":"","count":1}"#;
        session_store
            .update_agent_config("runtime-only", agent)
            .await
            .expect("agent config");
        let before = session_store.get("runtime-only").await.unwrap().expect("session exists");
        let config = r#"{"workspace":{"snapshotProvider":"","mountPath":"","host":"build-07"}}"#;
        session_store
            .update_runtime_config("runtime-only", config)
            .await
            .expect("update the runtime config");
        let row = session_store.get("runtime-only").await.unwrap().expect("session exists");
        assert_eq!(row.runtime_config.as_deref(), Some(config));
        assert_eq!(row.agent_config.as_deref(), Some(agent));
        assert_eq!(row.status, before.status);
        // Another tenant's row is out of reach.
        let other =
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());
        SessionStore::new(db.pool(), &other)
            .update_runtime_config("runtime-only", "{}")
            .await
            .expect("a no-op for another tenant");
        let row = session_store.get("runtime-only").await.unwrap().expect("session exists");
        assert_eq!(row.runtime_config.as_deref(), Some(config));
    }

    /// A second write of a session's row that carries no runtime
    /// configuration keeps the stored one; one that carries its own
    /// replaces it.
    #[tokio::test]
    async fn an_insert_without_a_runtime_config_keeps_the_stored_one() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        let stored = r#"{"sandbox":{"mode":"static"},"allowed_tools":["Read"]}"#;
        let named = r#"{"sandbox":{"mode":"dynamic"}}"#;
        for (written, workspace, kept) in [
            (Some(stored), "/first", stored),
            (None, "/second", stored),
            (Some(named), "/third", named),
        ] {
            let mut record = SessionRecord::new("written-twice", "queued", "2026-12-31T00:00:00Z");
            record.runtime_config = written.map(str::to_string);
            record.workspace_path = Some(workspace.to_string());
            session_store.insert(&record).await.expect("write the row");
            let row = session_store.get("written-twice").await.unwrap().expect("session exists");
            assert_eq!(row.workspace_path.as_deref(), Some(workspace));
            assert_eq!(
                row.runtime_config.as_deref(),
                Some(kept),
                "the runtime configuration after {workspace}"
            );
        }
    }

    /// The acknowledged model replaces only the `default` launch placeholder.
    /// A write that names a different model is a new choice (a model switch
    /// recorded through `update`), and it must land.
    #[tokio::test]
    async fn lifecycle_update_with_a_named_model_replaces_the_acknowledged_one() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        test_insert_minimal_session_row(db.pool(), "switched-model", tenant_ctx.org_id().as_str())
            .await
            .expect("insert session");
        session_store
            .update_agent_config(
                "switched-model",
                r#"{"agent":{"software":"claude","version":"latest"},"model":"default"}"#,
            )
            .await
            .expect("record launch config");
        session_store
            .update_selected_model("switched-model", "fable")
            .await
            .expect("persist acknowledged model");
        let mut record = session_store
            .get("switched-model")
            .await
            .expect("get session")
            .expect("session exists");
        record.agent_config = Some(
            r#"{"agent":{"software":"claude","version":"latest"},"model":"sonnet"}"#.to_string(),
        );
        session_store.update(&record).await.expect("lifecycle update");

        let row = session_store
            .get("switched-model")
            .await
            .expect("get session")
            .expect("session exists");
        let config: serde_json::Value =
            serde_json::from_str(row.agent_config.as_deref().unwrap()).unwrap();
        assert_eq!(config["model"], "sonnet", "{config}");
    }

    /// FHA-M8 G1: a hub replica's session store records the replica as the
    /// owner of each session it inserts, in the insert's transaction, and a
    /// second insert of the same session (the task handler and the session
    /// store persist it in either order) does not move it. A store with no
    /// owner, as on a single-node server, records none.
    ///
    /// Fails if the owner row is missing, moved, or written without an owner.
    #[tokio::test]
    async fn a_replica_records_itself_as_the_owner_of_the_sessions_it_inserts() {
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let on_a = SessionStore::new(db.pool(), &tenant).with_owner_node(Some("a".into()));
        let on_b = SessionStore::new(db.pool(), &tenant).with_owner_node(Some("b".into()));
        let single = SessionStore::new(db.pool(), &tenant);
        on_a.insert(&SessionRecord::new(
            "s-a",
            "running",
            "2026-12-01T00:00:00Z",
        ))
        .await
        .expect("insert on a");
        on_b.insert(&SessionRecord::new(
            "s-a",
            "running",
            "2026-12-01T00:00:00Z",
        ))
        .await
        .expect("insert the same session again on b");
        single
            .insert(&SessionRecord::new(
                "s-none",
                "running",
                "2026-12-01T00:00:00Z",
            ))
            .await
            .expect("insert with no owner");
        let owners = crate::SessionOwnerStore::new(db.pool());
        assert_eq!(owners.owner_of("s-a").await.unwrap().as_deref(), Some("a"));
        assert_eq!(owners.owner_of("s-none").await.unwrap(), None);
    }

    /// FHA-M8 G1: the replica whose executor claims a queued session owns
    /// it, whichever replica inserted it; a lost claim moves nothing.
    ///
    /// Fails if ownership stays with the inserting replica after another
    /// replica's executor claimed the session, or moves on a lost claim.
    #[tokio::test]
    async fn the_replica_that_claims_a_queued_session_owns_it() {
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let on_a = SessionStore::new(db.pool(), &tenant).with_owner_node(Some("a".into()));
        let on_b = SessionStore::new(db.pool(), &tenant).with_owner_node(Some("b".into()));
        on_a.insert(&SessionRecord::new("q", "queued", "2026-12-01T00:00:00Z"))
            .await
            .expect("insert on a");
        assert!(on_b.claim_queued("q").await.expect("b claims"));
        assert!(!on_a.claim_queued("q").await.expect("a's claim loses"));
        let owners = crate::SessionOwnerStore::new(db.pool());
        assert_eq!(owners.owner_of("q").await.unwrap().as_deref(), Some("b"));
        assert_eq!(on_a.get("q").await.unwrap().unwrap().status, "provisioning");
    }

    /// FHA-M8 G1: every path that makes a session live records its owner in
    /// the same transaction. A dormant session resumed through the
    /// compare-and-set on replica `a` is owned by `a` the moment it is
    /// `resuming`, so a replica `b` starting then adopts nothing; a revived
    /// session (interrupted, back to running) likewise. A move into a status
    /// that is not live records nothing.
    ///
    /// Fails if the move and the owner are separate writes (b would adopt a
    /// session a is resuming).
    #[tokio::test]
    async fn a_live_transition_records_its_owner_in_the_same_transaction() {
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let on_a = SessionStore::new(db.pool(), &tenant).with_owner_node(Some("a".into()));
        let single = SessionStore::new(db.pool(), &tenant);
        for (id, status) in [
            ("dormant", "dormant"),
            ("stopped", "interrupted"),
            ("q", "queued"),
        ] {
            single
                .insert(&SessionRecord::new(id, status, "2026-12-04T00:00:00Z"))
                .await
                .expect("insert with no owner");
        }
        let owners = crate::SessionOwnerStore::new(db.pool());

        assert!(on_a.compare_and_set_status("dormant", &["dormant"], "resuming").await.unwrap());
        assert!(on_a.revive_interrupted_session("stopped").await.unwrap());
        assert!(on_a.compare_and_set_status("q", &["queued"], "queued").await.unwrap());
        assert_eq!(
            owners.owner_of("dormant").await.unwrap().as_deref(),
            Some("a")
        );
        assert_eq!(
            owners.owner_of("stopped").await.unwrap().as_deref(),
            Some("a")
        );
        assert_eq!(
            owners.owner_of("q").await.unwrap(),
            None,
            "not live: no owner"
        );
        assert!(
            owners.adopt_unowned("b").await.unwrap().is_empty(),
            "a replica starting now adopts none of a's live sessions"
        );
    }

    /// FHA-M9 G2: a session that ends loses its executor route row, through
    /// either status write; a session that stays live keeps it. Fails if a
    /// route row could outlive its session.
    #[tokio::test]
    async fn an_ended_session_loses_its_executor_route() {
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);
        let routes = crate::ExecutorSessionRouteStore::new(db.pool());
        for id in ["ended-by-update", "ended-by-cas", "still-running"] {
            store
                .insert(&SessionRecord::new(id, "running", "2026-12-06T00:00:00Z"))
                .await
                .expect("insert");
            routes
                .upsert(&crate::ExecutorSessionRoute {
                    session_id: id.to_string(),
                    org_id: None,
                    executor_id: "exec".to_string(),
                    executor_session_id: id.to_string(),
                })
                .await
                .unwrap();
        }
        store
            .update_status("ended-by-update", "completed", Some("2026-12-06T01:00:00Z"))
            .await
            .unwrap();
        assert!(
            store
                .compare_and_set_status("ended-by-cas", &["running"], "failed")
                .await
                .unwrap()
        );
        store.update_status("still-running", "running", None).await.unwrap();
        assert_eq!(routes.get("ended-by-update").await.unwrap(), None);
        assert_eq!(routes.get("ended-by-cas").await.unwrap(), None);
        assert!(routes.get("still-running").await.unwrap().is_some());
    }

    /// FHA-M8 G1: a hub replica fails only the active VM sessions it owns.
    ///
    /// Fails if a session outside the owned set is failed, or one inside it
    /// is left running.
    #[tokio::test]
    async fn mark_active_vm_sessions_failed_among_fails_only_the_owned_sessions() {
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);
        for id in ["vm-session-mine", "vm-session-peers"] {
            test_insert_minimal_session_row(db.pool(), id, tenant.org_id().as_str())
                .await
                .expect("insert session row");
        }
        let mine = std::collections::HashSet::from(["vm-session-mine".to_string()]);
        let failed = store
            .mark_active_vm_sessions_failed_among("2026-12-01T00:00:00Z", Some(&mine))
            .await
            .expect("fail owned VM sessions");
        assert_eq!(failed, 1);
        let status = |id: &'static str| {
            let store = &store;
            async move { store.get(id).await.unwrap().unwrap().status }
        };
        assert_eq!(status("vm-session-mine").await, "failed");
        assert_eq!(status("vm-session-peers").await, "running");
    }

    #[tokio::test]
    async fn mark_active_vm_sessions_failed_reconciles_only_active_vm_rows_for_tenant() {
        let db = setup_test_db().await;
        let tenant_a = TenantContext::default();
        let tenant_b =
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());
        let store_a = SessionStore::new(db.pool(), &tenant_a);
        let store_b = SessionStore::new(db.pool(), &tenant_b);

        for (session_id, org_id) in [
            (
                "vm-session-tenant-a-provisioning",
                tenant_a.org_id().as_str(),
            ),
            ("vm-session-tenant-a-running", tenant_a.org_id().as_str()),
            ("vm-session-tenant-a-completed", tenant_a.org_id().as_str()),
            ("host-session-tenant-a-running", tenant_a.org_id().as_str()),
            ("vm-session-tenant-b-running", tenant_b.org_id().as_str()),
        ] {
            test_insert_minimal_session_row(db.pool(), session_id, org_id)
                .await
                .expect("insert session row");
        }
        store_a
            .update_status("vm-session-tenant-a-provisioning", "provisioning", None)
            .await
            .expect("mark tenant a VM provisioning");
        store_a
            .update_status(
                "vm-session-tenant-a-completed",
                "completed",
                Some("2026-06-01T00:00:00Z"),
            )
            .await
            .expect("mark tenant a VM completed");

        let marked = store_a
            .mark_active_vm_sessions_failed("2026-06-17T05:00:00Z")
            .await
            .expect("mark active VM sessions failed");

        assert_eq!(marked, 2);

        for session_id in [
            "vm-session-tenant-a-provisioning",
            "vm-session-tenant-a-running",
        ] {
            let record = store_a
                .get(session_id)
                .await
                .expect("get tenant a VM session")
                .expect("tenant a VM session exists");
            assert_eq!(record.status, "failed");
            assert_eq!(record.ended_at.as_deref(), Some("2026-06-17T05:00:00Z"));
        }

        let completed = store_a
            .get("vm-session-tenant-a-completed")
            .await
            .expect("get completed VM session")
            .expect("completed VM session exists");
        assert_eq!(completed.status, "completed");
        assert_eq!(completed.ended_at.as_deref(), Some("2026-06-01T00:00:00Z"));

        let host = store_a
            .get("host-session-tenant-a-running")
            .await
            .expect("get host session")
            .expect("host session exists");
        assert_eq!(host.status, "running");
        assert_eq!(host.ended_at, None);

        let tenant_b_vm = store_b
            .get("vm-session-tenant-b-running")
            .await
            .expect("get tenant b VM session")
            .expect("tenant b VM session exists");
        assert_eq!(tenant_b_vm.status, "running");
        assert_eq!(tenant_b_vm.ended_at, None);
    }

    #[tokio::test]
    async fn session_store_list_by_status_is_tenant_scoped() {
        let mut log = TestLog::new("session-store-list-by-status");
        let db = setup_test_db().await;
        let tenant_a = TenantContext::default();
        let tenant_b =
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());
        let store_a = SessionStore::new(db.pool(), &tenant_a);
        let store_b = SessionStore::new(db.pool(), &tenant_b);

        test_insert_minimal_session_row(db.pool(), "tenant-a-running", tenant_a.org_id().as_str())
            .await
            .expect("insert tenant a running session");
        test_insert_minimal_session_row(db.pool(), "tenant-a-stopped", tenant_a.org_id().as_str())
            .await
            .expect("insert tenant a stopped session");
        test_insert_minimal_session_row(db.pool(), "tenant-b-running", tenant_b.org_id().as_str())
            .await
            .expect("insert tenant b running session");
        store_a
            .update_status("tenant-a-stopped", "stopped", Some("2026-06-01T00:00:00Z"))
            .await
            .expect("mark tenant a control session stopped");
        log.record("inserted running/stopped sessions across tenants");

        let tenant_a_running =
            store_a.list_by_status("running").await.expect("list tenant a running sessions");
        let tenant_b_running =
            store_b.list_by_status("running").await.expect("list tenant b running sessions");

        assert_eq!(
            tenant_a_running.iter().map(|record| record.id.as_str()).collect::<Vec<_>>(),
            vec!["tenant-a-running"]
        );
        assert_eq!(
            tenant_b_running.iter().map(|record| record.id.as_str()).collect::<Vec<_>>(),
            vec!["tenant-b-running"]
        );
    }

    #[tokio::test]
    async fn session_store_filtered_prefix_pushes_pagination_into_sql() {
        let mut log = TestLog::new("session-store-filtered-prefix-pagination");
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);

        for index in 0..120u32 {
            let session_id = format!("bounded-session-{index:03}");
            test_insert_minimal_session_row(db.pool(), &session_id, tenant.org_id().as_str())
                .await
                .expect("insert bounded-list session");
            let mut record = store
                .get(&session_id)
                .await
                .expect("load inserted session")
                .expect("inserted session exists");
            record.project_id = Some("project-bounded".to_string());
            record.status = "completed".to_string();
            record.started_at = format!("2026-07-14T10:{:02}:00Z", index % 60);
            store.update(&record).await.expect("update bounded-list session");
        }
        log.record("inserted 120 matching persisted sessions");

        let page = store
            .list_filtered_prefix(
                &SessionListFilter {
                    status: Some("completed".to_string()),
                    project_id: Some("project-bounded".to_string()),
                    task_id: None,
                    ..SessionListFilter::default()
                },
                Some(3),
            )
            .await
            .expect("query bounded persisted prefix");

        assert_eq!(page.total, 120, "count must describe every matching row");
        assert_eq!(
            page.records.len(),
            3,
            "SQL LIMIT must bound decoded rows independently of total"
        );
        assert_eq!(
            page.records.iter().map(|record| record.id.as_str()).collect::<Vec<_>>(),
            vec![
                "bounded-session-119",
                "bounded-session-059",
                "bounded-session-118"
            ],
            "the bounded prefix must retain deterministic newest-first ordering"
        );
    }

    /// Two organizations' sessions, interleaved in `started_at` (organization
    /// A on even minutes, B on odd ones), `per_org` each, with org-level and
    /// team-owned rows in both.
    async fn interleaved_organizations(db: &Database, per_org: u32) -> [TenantContext; 2] {
        let tenants = [
            TenantContext::default(),
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap()),
        ];
        for index in 0..per_org * 2 {
            let tenant = &tenants[(index % 2) as usize];
            let session_id = format!("org{}-session-{index:05}", index % 2);
            test_insert_minimal_session_row(db.pool(), &session_id, tenant.org_id().as_str())
                .await
                .expect("insert session");
            let team = interleaved_team(index);
            sqlx::query("UPDATE sessions SET started_at = ?, status = 'completed', team_id = ? WHERE id = ?")
                .bind(format!(
                    "2026-07-{:02}T{:02}:{:02}:00+00:00",
                    1 + index / 1440,
                    (index / 60) % 24,
                    index % 60
                ))
                .bind(team)
                .bind(&session_id)
                .execute(db.pool())
                .await
                .expect("date session");
        }
        tenants
    }

    const TEAM_A: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    const TEAM_B: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";

    /// The team owning the `index`th of [`interleaved_organizations`]' rows.
    fn interleaved_team(index: u32) -> Option<&'static str> {
        match index % 3 {
            0 => Some(TEAM_A),
            1 => Some(TEAM_B),
            _ => None,
        }
    }

    /// The query plan SQLite chooses for `sql`, one line per step.
    async fn query_plan(db: &Database, sql: &str, org_id: &str, limited: bool) -> Vec<String> {
        let binds = sql.matches('?').count();
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut query = sqlx::query(&explain);
        for index in 0..binds {
            query = if limited && index + 1 == binds {
                query.bind(50_i64)
            } else if index == 0 {
                query.bind(org_id.to_string())
            } else {
                query.bind(TEAM_A.to_string())
            };
        }
        query
            .fetch_all(db.pool())
            .await
            .expect("explain")
            .iter()
            .map(|row| row.try_get::<String, _>("detail").expect("plan detail"))
            .collect()
    }

    /// Hub Hot-Path Performance L4: the listing's page, its count and a
    /// keyset page search the organization's part of an index, from the key
    /// on. Comparing `CAST(org_id AS TEXT)` made SQLite scan every row of
    /// every organization and sort them all, for every page.
    #[tokio::test]
    async fn session_list_page_and_count_search_the_organization_index() {
        let db = setup_test_db().await;
        let [tenant, _] = interleaved_organizations(&db, 500).await;
        let team = TeamId::new(TEAM_A).unwrap();
        for team in [None, Some(&team)] {
            let after = SessionListFilter {
                after: Some(SessionListKey {
                    started_at: "2026-07-01T04:10:00+00:00".to_string(),
                    id: "org0-session-00250".to_string(),
                }),
                ..SessionListFilter::default()
            };
            for (sql, limited) in [
                (
                    session_list_count_sql(team, &SessionListFilter::default(), false),
                    false,
                ),
                (
                    session_list_rows_sql(team, &SessionListFilter::default(), false, true),
                    true,
                ),
                (session_list_rows_sql(team, &after, false, true), true),
            ] {
                let plan = query_plan(&db, &sql, tenant.org_id().as_str(), limited).await;
                assert!(
                    plan.iter().any(|step| step.starts_with("SEARCH sessions USING")),
                    "the listing searches an index of sessions: {sql}\n{plan:#?}"
                );
                assert!(
                    !plan.iter().any(|step| step.starts_with("SCAN sessions")),
                    "the listing scans no sessions: {sql}\n{plan:#?}"
                );
                assert!(
                    !plan.iter().any(|step| step == "USE TEMP B-TREE FOR ORDER BY"),
                    "the listing sorts no more than the rows of one started_at: {sql}\n{plan:#?}"
                );
            }
        }
    }

    /// The organization scope compares `org_id` as SQLite stores it (text),
    /// so it matches the organization's rows, all of them and only them, in a
    /// page and in its count, with or without a team.
    #[tokio::test]
    async fn session_list_never_crosses_organizations() {
        let db = setup_test_db().await;
        let tenants = interleaved_organizations(&db, 60).await;
        let types = sqlx::query_scalar::<_, String>("SELECT DISTINCT typeof(org_id) FROM sessions")
            .fetch_all(db.pool())
            .await
            .expect("org_id types");
        assert_eq!(types, vec!["text".to_string()], "org_id is written as text");
        for (org, tenant) in tenants.iter().enumerate() {
            for team in [None, Some(TEAM_A)] {
                // Newest first: started_at grows with the index.
                let expected = (0..120u32)
                    .rev()
                    .filter(|index| *index % 2 == org as u32)
                    .filter(|index| team.is_none() || interleaved_team(*index) != Some(TEAM_B))
                    .map(|index| format!("org{org}-session-{index:05}"))
                    .collect::<Vec<_>>();
                let store = SessionStore::new(db.pool(), tenant)
                    .with_team(team.map(|team| TeamId::new(team).unwrap()));
                let all = store
                    .list_filtered_prefix(&SessionListFilter::default(), None)
                    .await
                    .expect("whole listing");
                let page = store
                    .list_filtered_prefix(&SessionListFilter::default(), Some(7))
                    .await
                    .expect("first page");
                let ids = |page: &SessionListPage| {
                    page.records.iter().map(|record| record.id.clone()).collect::<Vec<_>>()
                };
                assert_eq!(ids(&all), expected, "organization {org}, team {team:?}");
                assert_eq!(page.total, expected.len(), "the count is the scope's");
                assert_eq!(all.total, expected.len(), "the count is the scope's");
                assert_eq!(
                    ids(&page),
                    expected[..7].to_vec(),
                    "the page is the scope's newest"
                );
            }
        }
    }

    /// Keyset pages, walked from the first by the last row of each, are the
    /// scope's listing cut in pages: every row once, in order, none of
    /// another organization or team, and the count is the scope's on each.
    /// The key comes from a client, so it narrows within the scope only: a
    /// key naming another organization's row still lists only this one's.
    #[tokio::test]
    async fn keyset_pages_walk_the_scope_and_only_the_scope() {
        let db = setup_test_db().await;
        let tenants = interleaved_organizations(&db, 60).await;
        // Same-second ties: the id decides.
        sqlx::query("UPDATE sessions SET started_at = '2026-07-01T00:30:00+00:00' WHERE started_at > '2026-07-01T00:20:00+00:00' AND started_at < '2026-07-01T00:40:00+00:00'")
            .execute(db.pool())
            .await
            .expect("tie sessions");
        for (org, tenant) in tenants.iter().enumerate() {
            for team in [None, Some(TEAM_A)] {
                let store = SessionStore::new(db.pool(), tenant)
                    .with_team(team.map(|team| TeamId::new(team).unwrap()));
                let all = store
                    .list_filtered_prefix(&SessionListFilter::default(), None)
                    .await
                    .expect("whole listing");
                let mut walked = Vec::new();
                let mut after = None;
                loop {
                    let page = store
                        .list_filtered_prefix(
                            &SessionListFilter {
                                after: after.clone(),
                                ..SessionListFilter::default()
                            },
                            Some(7),
                        )
                        .await
                        .expect("keyset page");
                    assert_eq!(page.total, all.records.len(), "the count ignores the key");
                    let Some(last) = page.records.last() else {
                        break;
                    };
                    after = Some(SessionListKey {
                        started_at: last.started_at.clone(),
                        id: last.id.clone(),
                    });
                    walked.extend(page.records.iter().map(|record| record.id.clone()));
                }
                assert_eq!(
                    walked,
                    all.records.iter().map(|record| record.id.clone()).collect::<Vec<_>>(),
                    "organization {org}, team {team:?}"
                );

                let foreign = SessionListKey {
                    started_at: "2026-07-01T01:00:00+00:00".to_string(),
                    id: format!("org{}-session-00061", 1 - org),
                };
                let page = store
                    .list_filtered_prefix(
                        &SessionListFilter {
                            after: Some(foreign),
                            ..SessionListFilter::default()
                        },
                        None,
                    )
                    .await
                    .expect("page after a foreign key");
                assert!(!page.records.is_empty());
                assert!(
                    page.records.iter().all(|record| record.id.starts_with(&format!("org{org}-"))),
                    "a key never widens the scope"
                );
            }
        }
    }

    #[tokio::test]
    async fn session_store_filtered_prefix_and_existing_ids_preserve_team_scope() {
        let mut log = TestLog::new("session-store-filtered-prefix-team-scope");
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let team_a = TeamId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();
        let team_b = TeamId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap();

        for session_id in ["org-session", "team-a-session", "team-b-session"] {
            test_insert_minimal_session_row(db.pool(), session_id, tenant.org_id().as_str())
                .await
                .expect("insert scoped session");
        }
        for (session_id, team_id) in [
            ("team-a-session", team_a.as_str()),
            ("team-b-session", team_b.as_str()),
        ] {
            sqlx::query("UPDATE sessions SET team_id = ? WHERE id = ?")
                .bind(team_id)
                .bind(session_id)
                .execute(db.pool())
                .await
                .expect("assign session team");
        }
        log.record("inserted org-level and two team-scoped sessions");

        let store = SessionStore::new(db.pool(), &tenant).with_team(Some(team_a));
        let page = store
            .list_filtered_prefix(&SessionListFilter::default(), None)
            .await
            .expect("list active-team prefix");
        let visible = page.records.iter().map(|record| record.id.as_str()).collect::<HashSet<_>>();
        assert_eq!(page.total, 2);
        assert_eq!(visible, HashSet::from(["org-session", "team-a-session"]));

        let candidates =
            ["org-session", "team-a-session", "team-b-session"].map(ToString::to_string);
        let existing = store.existing_ids(&candidates).await.expect("find active-team ids");
        assert_eq!(
            existing,
            HashSet::from(["org-session".to_string(), "team-a-session".to_string()]),
            "bounded existence checks must not expose another team's rows"
        );
    }

    /// The list's identity filters in SQL (`specs/REST-Service/API.md`
    /// § List Sessions): a handle matches the latest binding of a session,
    /// current or released, so a superseded holder still matches and a
    /// session that moved to another name does not; a manager is the exact
    /// part after `@` (an `_` in it is not a wildcard); a parent is an exact,
    /// case-sensitive element of `parent_session_ids`; a child with no
    /// binding of its own matches no handle filter. Each case checks the
    /// count and the rows, which bind the same values separately.
    #[tokio::test]
    async fn session_store_filtered_prefix_filters_by_handle_manager_and_parent() {
        let mut log = TestLog::new("session-store-filtered-prefix-identity");
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        for session_id in ["s-a", "s-b", "s-old", "s-moved", "s-x", "s-a.child", "s-up"] {
            test_insert_minimal_session_row(db.pool(), session_id, &org)
                .await
                .expect("insert session");
        }
        // (session, qualifier, name, released): `s-old` held `term@mgr` on
        // host-a before `s-a` took it; `s-moved` held it on host-c and was
        // renamed; `s-x`'s manager differs from `mgr` only where `_` would
        // match any character.
        for (session_id, qualifier, name, released) in [
            ("s-old", "host-a", "term@mgr", true),
            ("s-a", "host-a", "term@mgr", false),
            ("s-b", "host-b", "term@mgr", false),
            ("s-moved", "host-c", "term@mgr", true),
            ("s-moved", "host-c", "renamed@mgr", false),
            ("s-x", "host-a", "other@mgrx", false),
            ("s-up", "host-a", "up@m_r", false),
        ] {
            sqlx::query(
                "INSERT INTO session_handles (org_id, session_id, scope_kind, qualifier, name, \
                 origin, bound_at, released_at, release_reason) \
                 VALUES (?, ?, 'host', ?, ?, 'requested', '2026-11-17T00:00:00Z', ?, ?)",
            )
            .bind(&org)
            .bind(session_id)
            .bind(qualifier)
            .bind(name)
            .bind(released.then_some("2026-11-17T00:00:01Z"))
            .bind(released.then_some("renamed"))
            .execute(db.pool())
            .await
            .expect("bind a handle");
        }
        sqlx::query("UPDATE sessions SET parent_session_ids = ? WHERE id = ?")
            .bind(r#"["s-a"]"#)
            .bind("s-a.child")
            .execute(db.pool())
            .await
            .expect("parent the child");
        sqlx::query("UPDATE sessions SET parent_session_ids = ? WHERE id = ?")
            .bind(r#"["S-A","s-ab"]"#)
            .bind("s-x")
            .execute(db.pool())
            .await
            .expect("parent a session on near-miss ids");
        log.record("seeded sessions, bindings and parents");

        let store = SessionStore::new(db.pool(), &tenant);
        let handle = |qualifier: Option<&str>, name: &str| SessionHandleFilter {
            qualifier: qualifier.map(str::to_string),
            name: name.to_string(),
        };
        let cases: Vec<(SessionListFilter, Vec<&str>)> = vec![
            (
                SessionListFilter {
                    handle: Some(handle(Some("host-a"), "term@mgr")),
                    ..SessionListFilter::default()
                },
                vec!["s-a", "s-old"],
            ),
            (
                SessionListFilter {
                    handle: Some(handle(None, "term@mgr")),
                    ..SessionListFilter::default()
                },
                vec!["s-a", "s-b", "s-old"],
            ),
            (
                SessionListFilter {
                    manager: Some("mgr".to_string()),
                    ..SessionListFilter::default()
                },
                vec!["s-a", "s-b", "s-moved", "s-old"],
            ),
            (
                SessionListFilter {
                    manager: Some("mgrx".to_string()),
                    ..SessionListFilter::default()
                },
                vec!["s-x"],
            ),
            (
                SessionListFilter {
                    manager: Some("m_r".to_string()),
                    ..SessionListFilter::default()
                },
                vec!["s-up"],
            ),
            (
                SessionListFilter {
                    manager: Some("mxr".to_string()),
                    ..SessionListFilter::default()
                },
                vec![],
            ),
            (
                SessionListFilter {
                    parent_session_id: Some("s-a".to_string()),
                    ..SessionListFilter::default()
                },
                vec!["s-a.child"],
            ),
            (
                SessionListFilter {
                    parent_session_id: Some("s-a".to_string()),
                    handle: Some(handle(None, "term@mgr")),
                    ..SessionListFilter::default()
                },
                vec![],
            ),
        ];
        for (filter, expected) in cases {
            let page = store.list_filtered_prefix(&filter, None).await.expect("filtered list");
            let mut ids: Vec<&str> = page.records.iter().map(|record| record.id.as_str()).collect();
            ids.sort_unstable();
            log.record(format!("{filter:?} -> {ids:?} (total {})", page.total));
            assert_eq!(ids, expected, "{filter:?}");
            assert_eq!(page.total, expected.len(), "{filter:?}");
        }
    }

    #[tokio::test]
    async fn session_list_schema_validation_detects_missing_sessions_table_without_scanning() {
        let mut log = TestLog::new("session-list-schema-validation");
        let db = setup_test_db().await;
        SessionStore::validate_list_schema(db.pool())
            .await
            .expect("migrated schema should be list-compatible");
        log.record("validated migrated session-list schema");

        sqlx::query("DROP TABLE sessions")
            .execute(db.pool())
            .await
            .expect("drop sessions table for stale-schema fixture");
        let error = SessionStore::validate_list_schema(db.pool())
            .await
            .expect_err("missing sessions table must fail readiness validation");
        assert!(
            error.to_string().contains("no such table: sessions"),
            "schema validation must preserve the restartable SQLite diagnostic: {error}"
        );
    }

    #[tokio::test]
    async fn session_list_schema_validation_detects_missing_org_predicate_column() {
        let mut log = TestLog::new("session-list-schema-validation-org-column");
        let db = setup_test_db().await;

        sqlx::query("ALTER TABLE task_launch_params RENAME COLUMN org_id TO legacy_org_id")
            .execute(db.pool())
            .await
            .expect("rename required task launch org column");
        log.record("renamed task_launch_params.org_id in stale-schema fixture");

        let error = SessionStore::validate_list_schema(db.pool())
            .await
            .expect_err("missing org predicate column must fail readiness validation");
        assert!(
            error.to_string().contains("org_id"),
            "schema validation must identify the missing list predicate column: {error}"
        );
    }

    #[tokio::test]
    async fn session_store_detects_active_starting_point_artifact_references() {
        let mut log = TestLog::new("session-store-active-starting-point-artifact");
        let db = setup_test_db().await;
        let tenant_a = TenantContext::default();
        let tenant_b =
            TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());
        let store_a = SessionStore::new(db.pool(), &tenant_a);
        let store_b = SessionStore::new(db.pool(), &tenant_b);

        test_insert_minimal_session_row(
            db.pool(),
            "tenant-a-running-image",
            tenant_a.org_id().as_str(),
        )
        .await
        .expect("insert tenant a running image session");
        let mut running = store_a
            .get("tenant-a-running-image")
            .await
            .expect("get tenant a running session")
            .expect("tenant a running session exists");
        running.status = "running".to_string();
        running.base_snapshot_id = Some("sp-image-running".to_string());
        running.starting_point_artifact_identity = Some("sp-artifact-running".to_string());
        store_a.update(&running).await.expect("persist running image session");

        test_insert_minimal_session_row(
            db.pool(),
            "tenant-a-paused-image",
            tenant_a.org_id().as_str(),
        )
        .await
        .expect("insert tenant a paused image session");
        let mut active = store_a
            .get("tenant-a-paused-image")
            .await
            .expect("get tenant a session")
            .expect("tenant a session exists");
        active.status = "paused".to_string();
        active.base_snapshot_id = Some("sp-image-paused".to_string());
        active.starting_point_artifact_identity = Some("sp-artifact-paused".to_string());
        store_a.update(&active).await.expect("persist active image session");

        test_insert_minimal_session_row(
            db.pool(),
            "tenant-a-completed-image",
            tenant_a.org_id().as_str(),
        )
        .await
        .expect("insert completed image session");
        let mut completed = store_a
            .get("tenant-a-completed-image")
            .await
            .expect("get completed session")
            .expect("completed session exists");
        completed.status = "completed".to_string();
        completed.base_snapshot_id = Some("sp-image-completed".to_string());
        completed.starting_point_artifact_identity = Some("sp-artifact-completed".to_string());
        store_a.update(&completed).await.expect("persist completed image session");

        test_insert_minimal_session_row(
            db.pool(),
            "tenant-b-paused-image",
            tenant_b.org_id().as_str(),
        )
        .await
        .expect("insert tenant b paused image session");
        let mut tenant_b_session = store_b
            .get("tenant-b-paused-image")
            .await
            .expect("get tenant b session")
            .expect("tenant b session exists");
        tenant_b_session.status = "paused".to_string();
        tenant_b_session.base_snapshot_id = Some("sp-image-active".to_string());
        tenant_b_session.starting_point_artifact_identity =
            Some("sp-artifact-tenant-b".to_string());
        store_b.update(&tenant_b_session).await.expect("persist tenant b image session");
        log.record("inserted active, terminal, and cross-tenant image session references");

        assert!(
            store_a
                .starting_point_in_use("sp-image-running")
                .await
                .expect("check running starting point active"),
            "running sessions must protect starting-point ids"
        );
        assert!(
            store_a
                .starting_point_artifact_in_use("sp-artifact-running")
                .await
                .expect("check running artifact active"),
            "running sessions must protect artifact ids"
        );
        assert!(
            store_a
                .starting_point_in_use("sp-image-paused")
                .await
                .expect("check paused starting point active"),
            "paused sessions are resumable and must protect starting-point ids"
        );
        assert!(
            store_a
                .starting_point_artifact_in_use("sp-artifact-paused")
                .await
                .expect("check paused artifact active"),
            "paused sessions are resumable and must protect artifact ids"
        );
        assert!(
            !store_a
                .starting_point_artifact_in_use("sp-artifact-completed")
                .await
                .expect("check terminal artifact"),
            "terminal sessions must not pin image artifacts"
        );
        assert!(
            !store_a
                .starting_point_artifact_in_use("sp-artifact-tenant-b")
                .await
                .expect("check cross-tenant artifact"),
            "tenant scoping must prevent cross-tenant artifact pins"
        );
    }

    /// A session whose **work** has ended while its **resources** are still
    /// held keeps pinning the starting point and the image artifact it was
    /// taken from; a session whose resources went back does not.
    ///
    /// ## Why this asymmetry is the subtlest decision in the taxonomy
    ///
    /// `finished` and `reclaimed` are both terminal — every monitor and waiter
    /// leaves on either (`SessionStatus::is_terminal`). The in-use lists below
    /// are the one place where that is the wrong question. What they ask is
    /// "is anything of this session's still allocated", and `finished` is the
    /// single terminal status for which the answer is yes: it means the agent
    /// exited and the workspace clone is still on disk, deliberately, waiting
    /// for a teardown that has not run.
    ///
    /// So `finished` had to be ADDED to these lists even though it is
    /// terminal, and `reclaimed` had to be LEFT OFF even though it reads like
    /// its sibling. Getting it the other way round is silent in both
    /// directions and destructive in one:
    ///
    ///   * `finished` missing ⇒ the starting point, or the image artifact, is
    ///     tombstoned out from under a clone that is still mounted. The clone
    ///     survives the row that named its origin, and the next thing to
    ///     consult the origin finds a tombstone.
    ///   * `reclaimed` present ⇒ nothing is ever collectable, because a
    ///     session that gave its substrate back still counts as holding it.
    ///
    /// Neither shows up as a failure anywhere else, which is why it is pinned
    /// here rather than left to the predicate's doc comment.
    ///
    /// @tag session-lifecycle
    /// @tag session-supervision
    /// @spec specs/Agent-Session-Supervision.md
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    async fn a_finished_session_still_pins_its_starting_point_and_a_reclaimed_one_does_not() {
        let mut log = TestLog::new("session-store-resource-axis-in-use");
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let sessions = SessionStore::new(db.pool(), &tenant);

        // One session per resource-axis status, each holding a starting point
        // and an image artifact of its own so the two cases cannot mask each
        // other.
        for (session_id, status, snapshot, artifact) in [
            (
                "resource-axis-finished",
                "finished",
                "sp-image-finished",
                "sp-artifact-finished",
            ),
            (
                "resource-axis-reclaimed",
                "reclaimed",
                "sp-image-reclaimed",
                "sp-artifact-reclaimed",
            ),
        ] {
            test_insert_minimal_session_row(db.pool(), session_id, tenant.org_id().as_str())
                .await
                .expect("insert a resource-axis session row");
            let mut record = sessions
                .get(session_id)
                .await
                .expect("read the session back")
                .expect("the session row exists");
            record.status = status.to_string();
            record.base_snapshot_id = Some(snapshot.to_string());
            record.starting_point_artifact_identity = Some(artifact.to_string());
            sessions.update(&record).await.expect("persist the resource-axis status");
        }
        log.record(
            "inserted one `finished` and one `reclaimed` session, each holding a starting point",
        );

        assert!(
            sessions
                .starting_point_in_use("sp-image-finished")
                .await
                .expect("check the starting point a finished session holds"),
            "a `finished` session's resources are still held, so its starting point must              stay in use — leaving `finished` off this list is how a starting point is              tombstoned under a clone that is still on disk"
        );
        assert!(
            sessions
                .starting_point_artifact_in_use("sp-artifact-finished")
                .await
                .expect("check the artifact a finished session holds"),
            "a `finished` session's image artifact must stay pinned for the same reason"
        );
        assert!(
            !sessions
                .starting_point_in_use("sp-image-reclaimed")
                .await
                .expect("check the starting point a reclaimed session named"),
            "`reclaimed` means the substrate went back, so it must NOT pin a starting              point — counting it would make nothing ever collectable"
        );
        assert!(
            !sessions
                .starting_point_artifact_in_use("sp-artifact-reclaimed")
                .await
                .expect("check the artifact a reclaimed session named"),
            "`reclaimed` must not pin an image artifact either"
        );
    }

    // =========================================================================
    // FeedbackType tests
    // =========================================================================

    #[test]
    fn test_feedback_type_display() {
        assert_eq!(FeedbackType::Question.to_string(), "question");
        assert_eq!(FeedbackType::Options.to_string(), "options");
        assert_eq!(FeedbackType::Confirmation.to_string(), "confirmation");
        assert_eq!(FeedbackType::Information.to_string(), "information");
    }

    #[test]
    fn test_feedback_type_from_str() {
        assert_eq!(
            FeedbackType::from_str("question").unwrap(),
            FeedbackType::Question
        );
        assert_eq!(
            FeedbackType::from_str("OPTIONS").unwrap(),
            FeedbackType::Options
        );
        assert_eq!(
            FeedbackType::from_str("Confirmation").unwrap(),
            FeedbackType::Confirmation
        );
        assert!(FeedbackType::from_str("invalid").is_err());
    }

    // =========================================================================
    // FeedbackStatus tests
    // =========================================================================

    #[test]
    fn test_feedback_status_display() {
        assert_eq!(FeedbackStatus::Pending.to_string(), "pending");
        assert_eq!(FeedbackStatus::Answered.to_string(), "answered");
        assert_eq!(FeedbackStatus::Expired.to_string(), "expired");
        assert_eq!(FeedbackStatus::Withdrawn.to_string(), "withdrawn");
    }

    #[test]
    fn test_feedback_status_from_str() {
        assert_eq!(
            FeedbackStatus::from_str("pending").unwrap(),
            FeedbackStatus::Pending
        );
        assert_eq!(
            FeedbackStatus::from_str("ANSWERED").unwrap(),
            FeedbackStatus::Answered
        );
        assert!(FeedbackStatus::from_str("invalid").is_err());
    }

    // =========================================================================
    // FeedbackRequestStore tests
    // =========================================================================

    #[tokio::test]
    async fn test_feedback_request_create_and_get() {
        let db = setup_test_db().await;

        // Create a task first (required for foreign key constraint)
        insert_test_task(&db, "test-task").await;

        // Create a feedback request
        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "What is your favorite color?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: Some("test/content".to_string()),
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        assert_eq!(feedback.task_id, "test-task".to_string());
        assert_eq!(feedback.feedback_type, FeedbackType::Question);
        assert_eq!(feedback.question, "What is your favorite color?");
        assert_eq!(feedback.status, FeedbackStatus::Pending);
        assert!(feedback.response.is_none());
        assert_eq!(feedback.content_dir, Some("test/content".to_string()));

        // Get the feedback request by ID
        let retrieved = feedback_store.get(feedback.id).await.unwrap().unwrap();
        assert_eq!(retrieved.id, feedback.id);
        assert_eq!(retrieved.question, feedback.question);
    }

    #[tokio::test]
    async fn test_create_login_request_record() {
        let db = setup_test_db().await;
        let tenant_ctx = TenantContext::default();
        let store = LoginRequestStore::new(&db, &tenant_ctx);

        // A top-level login request can be created WITHOUT a task or session:
        // this is what lets a bare `ah ask` raise and block on one.
        let created = store
            .create(&CreateLoginRequestParams {
                provider: "gemini".to_string(),
                task_id: None,
                session_id: None,
                owner: None,
                surface: None,
                profile_path: "/managed/profiles/gemini".to_string(),
                expires_at: None,
            })
            .await
            .unwrap();

        assert_eq!(created.provider, "gemini");
        assert_eq!(created.status, LoginStatus::Pending);
        assert!(created.task_id.is_none());
        assert!(created.session_id.is_none());
        assert_eq!(created.profile_path, "/managed/profiles/gemini");
        assert!(created.completed_at.is_none());
        assert!(created.is_pending());
        assert!(!created.is_terminal());

        // Round-trips through the tenant-scoped store.
        let fetched = store.get(created.id).await.unwrap().unwrap();
        assert_eq!(fetched.id, created.id);
        assert_eq!(fetched.provider, "gemini");
        assert_eq!(fetched.status, LoginStatus::Pending);
        assert!(fetched.task_id.is_none());
        assert!(fetched.session_id.is_none());
        assert_eq!(fetched.profile_path, "/managed/profiles/gemini");

        // Appears in the tenant-scoped list.
        let listed = store.list(&LoginRequestFilter::default()).await.unwrap();
        assert!(listed.iter().any(|r| r.id == created.id));

        // Only Pending may transition, and only into a terminal state. A
        // completion stamps completed_at.
        let completed = store.complete(created.id).await.unwrap();
        assert_eq!(completed.status, LoginStatus::Completed);
        assert!(completed.completed_at.is_some());
        assert!(completed.is_terminal());

        // Terminal states are final: a second transition is rejected.
        let err = store.withdraw(created.id).await.unwrap_err();
        assert!(
            err.to_string().contains("Cannot transition"),
            "unexpected error: {err}"
        );

        // A task-linked login request is also supported.
        let linked = store
            .create(&CreateLoginRequestParams {
                provider: "chatgpt".to_string(),
                task_id: Some("task-abc".to_string()),
                session_id: Some("sess-xyz".to_string()),
                owner: None,
                surface: None,
                profile_path: "/managed/profiles/chatgpt".to_string(),
                expires_at: None,
            })
            .await
            .unwrap();
        let by_task = store
            .list(&LoginRequestFilter {
                task_id: Some("task-abc".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(by_task.len(), 1);
        assert_eq!(by_task[0].id, linked.id);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_login_request_create_readback_file_pool_under_contention() {
        let mut log = TestLog::new("login-request-create-readback-file-pool");
        let temp = tempfile::tempdir().expect("create login request test directory");
        let database_url = format!("sqlite:{}", temp.path().join("state.sqlite").display());
        let db = Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 2,
                max_connections: 2,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed database");
        let tenant = TenantContext::default();
        let store = LoginRequestStore::new(&db, &tenant);
        let mut reader = db.pool().acquire().await.expect("reserve reader connection");

        for index in 0..128 {
            let task_id = format!("login-readback-task-{index}");
            let created = store
                .create(&CreateLoginRequestParams {
                    provider: "chatgpt".to_string(),
                    task_id: Some(task_id.clone()),
                    session_id: None,
                    owner: Some(tenant.org_id().as_str().to_string()),
                    surface: None,
                    profile_path: "/managed/profiles/chatgpt".to_string(),
                    expires_at: None,
                })
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "login request create failed: {error}; log={}",
                        log.path.display()
                    )
                });
            let row = sqlx::query("SELECT task_id FROM login_requests WHERE id = ? AND org_id = ?")
                .bind(created.id.0)
                .bind(tenant.org_id().as_str())
                .fetch_optional(&mut *reader)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "cross-connection login request read failed: {error}; log={}",
                        log.path.display()
                    )
                });
            let persisted_task_id = row
                .as_ref()
                .map(|row| row.try_get::<Option<String>, _>(0))
                .transpose()
                .expect("decode persisted task id")
                .flatten();
            log.record(format!(
                "iteration={index} id={} task_id={persisted_task_id:?}",
                created.id.0
            ));
            assert_eq!(
                persisted_task_id.as_deref(),
                Some(task_id.as_str()),
                "create must commit the task-linked row before returning; log={}",
                log.path.display()
            );
        }
    }

    fn fs_snapshot_record(session_id: &str, ts: &str, reference: &str) -> FsSnapshotRecord {
        FsSnapshotRecord {
            id: 0,
            session_id: session_id.to_string(),
            ts: ts.to_string(),
            provider: "agentharborfs".to_string(),
            ref_: Some(reference.to_string()),
            path: Some("/workspace".to_string()),
            parent_id: None,
            metadata: Some(format!(r#"{{"label":"{reference}"}}"#)),
        }
    }

    /// The SQLite path of `FsSnapshotStore` keeps its behaviour: rows are
    /// stored and returned exactly as given, ordered by `ts`, and scoped to
    /// the store's tenant.
    #[tokio::test]
    async fn fs_snapshot_store_round_trips_per_tenant_on_sqlite() {
        let db = setup_test_db().await;
        let tenant = TenantContext::default();
        let other = TenantContext::new(
            TenantId::new("11111111-1111-4111-8111-111111111111").expect("tenant id"),
        );
        sqlx::query("INSERT INTO orgs (id, name, slug, status, created_at) VALUES (?, ?, ?, ?, ?)")
            .bind(other.org_id().as_str())
            .bind("other")
            .bind("other")
            .bind("active")
            .bind("2026-09-24T00:00:00Z")
            .execute(db.pool())
            .await
            .expect("insert other tenant");
        test_insert_minimal_session_row(db.pool(), "session-1", tenant.org_id().as_str())
            .await
            .expect("insert session");
        let store = FsSnapshotStore::new(&db, &tenant);
        let later = store
            .insert(&fs_snapshot_record(
                "session-1",
                "2026-09-24T10:00:02+00:00",
                "head",
            ))
            .await
            .expect("insert later snapshot");
        let earlier = store
            .insert(&fs_snapshot_record(
                "session-1",
                "2026-09-24T10:00:01+00:00",
                "base",
            ))
            .await
            .expect("insert earlier snapshot");
        let listed = store.list_by_session("session-1").await.expect("list snapshots");
        assert_eq!(
            listed
                .iter()
                .map(|record| (
                    record.id,
                    record.ts.as_str(),
                    record.ref_.as_deref(),
                    record.metadata.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![
                (
                    earlier,
                    "2026-09-24T10:00:01+00:00",
                    Some("base"),
                    Some(r#"{"label":"base"}"#)
                ),
                (
                    later,
                    "2026-09-24T10:00:02+00:00",
                    Some("head"),
                    Some(r#"{"label":"head"}"#)
                ),
            ]
        );
        let other_listed = FsSnapshotStore::new(&db, &other)
            .list_by_session("session-1")
            .await
            .expect("list as another tenant");
        assert!(
            other_listed.is_empty(),
            "another tenant must not see the rows"
        );
    }

    /// `FsSnapshotStore::insert` opens a tenant transaction whose first and
    /// only statement is the INSERT, so on SQLite it waits for a concurrent
    /// writer (busy_timeout) instead of failing with "database is locked".
    #[tokio::test]
    async fn fs_snapshot_insert_waits_for_a_concurrent_sqlite_writer() {
        let mut log = TestLog::new("fs-snapshot-insert-sqlite-writer-race");
        let temp = tempfile::tempdir().expect("create SQLite test directory");
        let database_url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 2,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database");
        let tenant = TenantContext::default();
        test_insert_minimal_session_row(db.pool(), "session-1", tenant.org_id().as_str())
            .await
            .expect("insert session");
        let store = FsSnapshotStore::new(&db, &tenant);

        let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("acquire SQLite writer lock");
        sqlx::query("UPDATE sessions SET status = 'paused' WHERE id = 'session-1'")
            .execute(&mut *blocker)
            .await
            .expect("stage concurrent session update");
        log.record("held a WAL writer transaction while FsSnapshotStore::insert started");

        let record = fs_snapshot_record("session-1", "2026-09-24T10:00:01+00:00", "base");
        let insert = store.insert(&record);
        let release_writer = async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            sqlx::query("COMMIT")
                .execute(&mut *blocker)
                .await
                .expect("commit concurrent writer");
        };
        let (inserted, ()) = tokio::join!(insert, release_writer);
        let inserted = inserted.unwrap_or_else(|error| {
            panic!(
                "the insert must wait for the active writer: {error}; log={}",
                log.display()
            )
        });
        log.record(format!("insert completed with id {inserted}"));
        drop(blocker);
        let listed = store.list_by_session("session-1").await.expect("list snapshots");
        assert_eq!(
            listed.iter().map(|record| record.id).collect::<Vec<_>>(),
            vec![inserted]
        );
    }

    #[tokio::test]
    async fn login_request_transition_waits_for_a_concurrent_sqlite_writer() {
        let mut log = TestLog::new("login-request-transition-sqlite-writer-race");
        let temp = tempfile::tempdir().expect("create SQLite test directory");
        let database_url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 2,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database");
        let tenant = TenantContext::default();
        let store = LoginRequestStore::new(&db, &tenant);
        let created = store
            .create(&CreateLoginRequestParams {
                provider: "chatgpt".to_string(),
                task_id: None,
                session_id: None,
                owner: None,
                surface: None,
                profile_path: "/managed/profiles/chatgpt".to_string(),
                expires_at: None,
            })
            .await
            .expect("create login request fixture");

        let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("acquire SQLite writer lock");
        sqlx::query("UPDATE login_requests SET owner = ? WHERE id = ?")
            .bind("concurrent writer committed")
            .bind(created.id.0)
            .execute(&mut *blocker)
            .await
            .expect("stage concurrent login request update");
        log.record("held a WAL writer transaction while LoginRequestStore::transition started");

        let transition = store.transition(created.id, LoginStatus::Completed);
        let release_writer = async {
            // A read-first transition would promote its read transaction while
            // this writer is active and fail at once with SQLITE_BUSY.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            sqlx::query("COMMIT")
                .execute(&mut *blocker)
                .await
                .expect("commit concurrent writer");
        };
        let (transitioned, ()) = tokio::join!(transition, release_writer);
        let transitioned = transitioned.unwrap_or_else(|error| {
            panic!(
                "write-first transition must wait for the active writer: {error}; log={}",
                log.path.display()
            )
        });
        log.record(format!("transition completed: {transitioned:?}"));
        assert_eq!(transitioned.status, LoginStatus::Completed);
        assert_eq!(
            transitioned.owner.as_deref(),
            Some("concurrent writer committed")
        );
        assert!(transitioned.completed_at.is_some());

        let again = store
            .transition(created.id, LoginStatus::Withdrawn)
            .await
            .expect_err("a terminal login request must not transition again");
        assert!(
            again
                .to_string()
                .contains("Cannot transition login request in 'completed' status"),
            "unexpected terminal-state error: {again}; log={}",
            log.path.display()
        );
        let missing = store
            .transition(LoginRequestId(created.id.0 + 1000), LoginStatus::Completed)
            .await
            .expect_err("a missing login request must not transition");
        assert!(
            missing.to_string().contains("not found"),
            "unexpected missing-request error: {missing}; log={}",
            log.path.display()
        );
        let after = store.get(created.id).await.expect("read back").expect("still present");
        assert_eq!(after.status, LoginStatus::Completed);
        log.record("terminal and missing transitions were refused without writing");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_feedback_request_create_readback_file_pool_under_contention() {
        let root = std::env::temp_dir().join(format!(
            "ah-local-db-feedback-readback-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).expect("create test dir");
        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-local-db");
        std::fs::create_dir_all(&log_dir).expect("create test log dir");
        let log_path = log_dir.join(format!("feedback-readback-{}.log", uuid::Uuid::new_v4()));
        let mut log = std::fs::File::create(&log_path).expect("create log");
        writeln!(log, "root={}", root.display()).expect("write log");

        let db_path = root.join("state.sqlite");
        let url = format!("sqlite:{}", db_path.display());
        let pool_config = crate::PoolConfig {
            min_connections: 2,
            max_connections: 2,
            ..Default::default()
        };
        let db = Database::open(&url, &pool_config).await.expect("open file-backed db");
        insert_test_task(&db, "feedback-readback-task").await;

        // Reserve one connection for reads. With a two-connection pool every
        // create must use the other connection, so this catches a create that
        // returns its SQLite RETURNING row before the write becomes visible to
        // another pooled connection.
        let mut reader = db.pool().acquire().await.expect("reserve reader connection");
        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        for idx in 0..128 {
            let feedback = feedback_store
                .create(&CreateFeedbackRequestParams {
                    questions: None,
                    task_id: "feedback-readback-task".to_string(),
                    feedback_type: FeedbackType::Question,
                    question: format!("Question {idx}?"),
                    options: None,
                    attachments: None,
                    context: None,
                    session_id: None,
                    content_dir: None,
                    timeout: None,
                    expires_at: None,
                    origin: None,
                })
                .await
                .unwrap_or_else(|err| {
                    panic!("feedback create failed: {err}; log={}", log_path.display())
                });

            let row =
                sqlx::query("SELECT COUNT(*) FROM feedback_requests WHERE id = ? AND org_id = ?")
                    .bind(feedback.id.0)
                    .bind(tenant_ctx.org_id().as_str())
                    .fetch_one(&mut *reader)
                    .await
                    .unwrap_or_else(|err| {
                        panic!(
                            "cross-connection feedback read failed: {err}; log={}",
                            log_path.display()
                        )
                    });
            let visible: i64 = row.try_get(0).expect("decode visibility count");
            writeln!(
                log,
                "iteration={idx} id={} visible={visible}",
                feedback.id.0
            )
            .expect("write visibility result");
            log.flush().expect("flush visibility result");
            assert_eq!(
                visible,
                1,
                "create must commit before returning to a different pooled reader; log={}",
                log_path.display()
            );
        }

        drop(reader);
        db.close().await;
        std::fs::remove_dir_all(&root).expect("remove test dir");
    }

    #[tokio::test]
    async fn test_feedback_request_with_options() {
        let db = setup_test_db().await;

        // Create task first (required for foreign key constraint)
        insert_test_task(&db, "test-task").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let options = serde_json::json!([
            {"id": "a", "label": "Option A"},
            {"id": "b", "label": "Option B"},
            {"id": "c", "label": "Option C"}
        ]);

        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Options,
                question: "Choose an option".to_string(),
                options: Some(options.clone()),
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        assert_eq!(feedback.feedback_type, FeedbackType::Options);
        assert!(feedback.options.is_some());
        assert_eq!(feedback.options.unwrap(), options);
    }

    #[tokio::test]
    async fn test_feedback_request_respond() {
        let db = setup_test_db().await;

        // Create task first (required for foreign key constraint)
        insert_test_task(&db, "test-task").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Confirmation,
                question: "Do you approve?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        assert!(feedback.is_pending());
        assert!(!feedback.is_terminal());

        // Respond to the feedback
        let response = serde_json::json!(true);
        let updated = feedback_store
            .respond(
                feedback.id,
                response.clone(),
                Some("approved".to_string()),
                None,
            )
            .await
            .unwrap();

        assert_eq!(updated.status, FeedbackStatus::Answered);
        assert!(updated.is_terminal());
        assert!(!updated.is_pending());
        assert_eq!(updated.response, Some(response));
        assert_eq!(updated.response_comment, Some("approved".to_string()));
    }

    /// `answered_at` records when an answer was given, and an answer to a
    /// request whose `expires_at` has passed is refused by the store itself.
    #[tokio::test]
    async fn test_feedback_request_records_answered_at_and_refuses_an_expired_answer() {
        let db = setup_test_db().await;
        insert_test_task(&db, "test-task").await;
        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let create = |expires_at: Option<String>| CreateFeedbackRequestParams {
            questions: None,
            task_id: "test-task".to_string(),
            feedback_type: FeedbackType::Question,
            question: "Ship it?".to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: None,
            content_dir: None,
            timeout: Some("60s".to_string()),
            expires_at,
            origin: None,
        };
        let in_time = feedback_store
            .create(&create(Some(
                (chrono::Utc::now() + chrono::Duration::minutes(5))
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string(),
            )))
            .await
            .unwrap();
        assert_eq!(in_time.answered_at, None);
        let before = chrono::Utc::now() - chrono::Duration::seconds(1);
        let answered = feedback_store
            .respond(in_time.id, serde_json::json!("yes"), None, None)
            .await
            .unwrap();
        let answered_at = chrono::DateTime::parse_from_rfc3339(
            answered.answered_at.as_deref().expect("answered_at is recorded"),
        )
        .unwrap();
        assert!(answered_at >= before && answered_at <= chrono::Utc::now());
        // Later bookkeeping moves `updated_at`, never `answered_at`.
        let touched = feedback_store
            .update(
                in_time.id,
                &UpdateFeedbackRequestParams {
                    status: None,
                    response: None,
                    response_comment: Some("noted".to_string()),
                    responder_user_id: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(touched.answered_at, answered.answered_at);

        let expired = feedback_store
            .create(&create(Some(
                (chrono::Utc::now() - chrono::Duration::seconds(1))
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string(),
            )))
            .await
            .unwrap();
        let refused = feedback_store
            .respond(expired.id, serde_json::json!("too late"), None, None)
            .await;
        // Refused as a CONFLICT (typed), not a generic failure: callers map
        // it to 409.
        assert!(
            matches!(&refused, Err(crate::Error::Conflict(detail)) if detail.contains("has expired")),
            "an answer after expires_at is refused as a conflict: {refused:?}"
        );
        let still = feedback_store.get(expired.id).await.unwrap().unwrap();
        assert_eq!(still.status, FeedbackStatus::Pending);
        assert_eq!(still.answered_at, None);
    }

    #[tokio::test]
    async fn test_feedback_request_cannot_respond_twice() {
        let db = setup_test_db().await;

        // Create task first (required for foreign key constraint)
        insert_test_task(&db, "test-task").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Test question".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        // First response succeeds
        feedback_store
            .respond(feedback.id, serde_json::json!("First answer"), None, None)
            .await
            .unwrap();

        // Second response should fail
        let result = feedback_store
            .respond(feedback.id, serde_json::json!("Second answer"), None, None)
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Cannot respond"));
    }

    #[tokio::test]
    async fn test_feedback_request_withdraw() {
        let db = setup_test_db().await;

        // Create task first (required for foreign key constraint)
        insert_test_task(&db, "test-task").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Information,
                question: "FYI: something happened".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        let withdrawn = feedback_store.withdraw(feedback.id).await.unwrap();
        assert_eq!(withdrawn.status, FeedbackStatus::Withdrawn);
        assert!(withdrawn.is_terminal());
    }

    /// Withdrawing a request and recording what became of its channel
    /// delivery is one write: the withdrawn record already carries the
    /// retraction, and a refused withdrawal records nothing.
    #[tokio::test]
    async fn test_feedback_request_withdraw_records_its_retraction_in_the_same_write() {
        let db = setup_test_db().await;
        insert_test_task(&db, "test-task").await;
        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Keep the guest checkout?".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();
        let delivered = serde_json::json!({ "channel": "telegram", "state": "delivered" });
        feedback_store.set_channel_delivery(feedback.id, &delivered).await.unwrap();

        let retracted = serde_json::json!({
            "channel": "telegram",
            "state": "retracted",
            "retraction": "deleted"
        });
        let withdrawn = feedback_store
            .withdraw_with_channel_delivery(feedback.id, Some(&retracted))
            .await
            .unwrap();
        assert_eq!(withdrawn.status, FeedbackStatus::Withdrawn);
        assert_eq!(withdrawn.channel_delivery.as_ref(), Some(&retracted));

        // Already withdrawn: refused, and the recorded delivery is untouched.
        let again = serde_json::json!({ "channel": "telegram", "state": "delivered" });
        assert!(
            feedback_store
                .withdraw_with_channel_delivery(feedback.id, Some(&again))
                .await
                .is_err()
        );
        let stored = feedback_store.get(feedback.id).await.unwrap().unwrap();
        assert_eq!(stored.channel_delivery.as_ref(), Some(&retracted));
    }

    /// A request's channel delivery is claimed once and recorded once: a
    /// second claim, a record without the claim's lease, and a take-over of a
    /// claim whose lease has not expired are all refused, and only an expired
    /// claim can be taken over or settled by a recovery sweep, which lists
    /// exactly the requests whose delivery is unfinished.
    #[tokio::test]
    async fn test_feedback_channel_delivery_is_claimed_and_recorded_once() {
        let db = setup_test_db().await;
        insert_test_task(&db, "test-task").await;
        let tenant_ctx = TenantContext::default();
        let store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let params = |question: &str| CreateFeedbackRequestParams {
            questions: None,
            task_id: "test-task".to_string(),
            feedback_type: FeedbackType::Question,
            question: question.to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: None,
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: Some(serde_json::json!({ "channel": "telegram" })),
        };
        let system = crate::SystemContext::new(crate::SystemPrivilege);
        let backlog = |grace: i64| {
            FeedbackRequestStore::list_delivery_backlog(db.pool(), &system, grace, 100)
        };
        let feedback = store.create(&params("Keep the guest checkout?")).await.unwrap();

        // A fresh request is in the backlog once it is older than the grace.
        assert!(
            backlog(3_600).await.unwrap().is_empty(),
            "too young to sweep"
        );
        assert_eq!(
            backlog(-1).await.unwrap(),
            vec![FeedbackDeliveryBacklogItem {
                org_id: tenant_ctx.org_id().as_str().to_string(),
                id: feedback.id,
                interrupted: false,
            }]
        );

        let unclaimed = FeedbackDeliveryPrecondition::Unclaimed;
        let lease = store
            .claim_channel_delivery(feedback.id, &unclaimed, 600)
            .await
            .unwrap()
            .expect("the first claim wins");
        assert_eq!(
            store.claim_channel_delivery(feedback.id, &unclaimed, 600).await.unwrap(),
            None,
            "a claimed delivery cannot be claimed again"
        );
        assert_eq!(
            store
                .claim_channel_delivery(
                    feedback.id,
                    &FeedbackDeliveryPrecondition::ClaimExpired,
                    600
                )
                .await
                .unwrap(),
            None,
            "a live claim cannot be taken over"
        );
        assert!(
            backlog(-1).await.unwrap().is_empty(),
            "a live claim is not swept"
        );

        let delivered = serde_json::json!({ "channel": "telegram", "state": "delivered" });
        let stale = FeedbackDeliveryPrecondition::Claimed("1970-01-01T00:00:00.000Z".to_string());
        assert!(
            store
                .record_channel_delivery(feedback.id, &stale, &delivered)
                .await
                .unwrap()
                .is_none(),
            "only the claim's holder records the outcome"
        );
        assert!(
            store
                .record_channel_delivery(feedback.id, &unclaimed, &delivered)
                .await
                .unwrap()
                .is_none(),
            "a claimed delivery is not recorded as unclaimed"
        );
        let recorded = store
            .record_channel_delivery(
                feedback.id,
                &FeedbackDeliveryPrecondition::Claimed(lease.clone()),
                &delivered,
            )
            .await
            .unwrap()
            .expect("the holder records");
        assert_eq!(recorded.channel_delivery.as_ref(), Some(&delivered));
        assert!(
            store
                .record_channel_delivery(
                    feedback.id,
                    &FeedbackDeliveryPrecondition::Claimed(lease),
                    &delivered
                )
                .await
                .unwrap()
                .is_none(),
            "a recorded delivery is final"
        );
        assert!(backlog(-1).await.unwrap().is_empty());

        // A claim whose lease expired is an interrupted delivery: swept as
        // such, and settled once.
        let interrupted = store.create(&params("Drop the coupon field?")).await.unwrap();
        store
            .claim_channel_delivery(interrupted.id, &unclaimed, -1)
            .await
            .unwrap()
            .expect("claimed");
        assert_eq!(
            backlog(3_600).await.unwrap(),
            vec![FeedbackDeliveryBacklogItem {
                org_id: tenant_ctx.org_id().as_str().to_string(),
                id: interrupted.id,
                interrupted: true,
            }]
        );
        let failed = serde_json::json!({ "channel": "telegram", "state": "failed" });
        let expired = FeedbackDeliveryPrecondition::ClaimExpired;
        assert!(
            store
                .record_channel_delivery(interrupted.id, &expired, &failed)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .record_channel_delivery(interrupted.id, &expired, &failed)
                .await
                .unwrap()
                .is_none()
        );
        assert!(backlog(-1).await.unwrap().is_empty());
    }

    /// The delivery state of request `id`: `(delivery_state, delivery_lease_until)`.
    async fn feedback_delivery_state(
        db: &Database,
        id: FeedbackRequestId,
    ) -> (String, Option<String>) {
        let mut conn = db.pool().acquire().await.unwrap();
        let sql = portable_conn(
            conn.as_mut(),
            "SELECT delivery_state, delivery_lease_until FROM feedback_requests WHERE id = ?",
        );
        let row = sqlx::query(&sql).bind(id.0).fetch_one(conn.as_mut()).await.unwrap();
        (row.try_get(0).unwrap(), row.try_get(1).unwrap())
    }

    /// The migrated PostgreSQL database `just test-rust-package` provides
    /// (`scripts/with-ephemeral-postgres.sh`). A missing or non-PostgreSQL
    /// `DATABASE_URL` fails the test instead of passing it vacuously.
    async fn package_postgres() -> Database {
        let url = std::env::var("DATABASE_URL")
            .expect("just test-rust-package must provide an ephemeral PostgreSQL DATABASE_URL");
        assert!(
            url.starts_with("postgres://") || url.starts_with("postgresql://"),
            "package test DATABASE_URL must target PostgreSQL"
        );
        Database::open_postgres(&url, &crate::connection::PostgresConfig::default())
            .await
            .unwrap_or_else(|error| panic!("open migrated PostgreSQL database: {error}"))
    }

    /// A Telegram-originated question on `task_id`.
    fn telegram_feedback_params(task_id: &str, question: &str) -> CreateFeedbackRequestParams {
        CreateFeedbackRequestParams {
            questions: None,
            task_id: task_id.to_string(),
            feedback_type: FeedbackType::Question,
            question: question.to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: None,
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: Some(serde_json::json!({ "channel": "telegram" })),
        }
    }

    /// The delivery backlog restricted to `ids`. The cross-tenant backlog of a
    /// shared PostgreSQL database also holds other tests' rows.
    async fn backlog_among(
        db: &Database,
        unclaimed_older_than_secs: i64,
        ids: &[FeedbackRequestId],
    ) -> Vec<FeedbackDeliveryBacklogItem> {
        let system = crate::SystemContext::new(crate::SystemPrivilege);
        FeedbackRequestStore::list_delivery_backlog(
            db.pool(),
            &system,
            unclaimed_older_than_secs,
            10_000,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|item| ids.contains(&item.id))
        .collect()
    }

    /// A withdrawal never drops the retraction a delivery on the channel
    /// needs, whatever it interleaves with: a withdrawal while the send is
    /// claimed leaves the claim to its holder, whose recorded delivery stays
    /// owed (`in_flight`, same lease) until it records the retraction; a
    /// holder that dies leaves it to the sweep once the lease expires; a
    /// withdrawal that read the row before the send was recorded re-arms the
    /// recorded delivery for retraction -- a delivered one, and one whose
    /// outcome is unknown, but not one that definitely failed; a sweep cannot
    /// close a withdrawn request's interrupted send as a plain failure, but
    /// does close an answered one's; and a retraction that failed transiently
    /// stays owed until its retry time. Fails if any of these leaves a
    /// withdrawn request's message on the channel with nothing that will take
    /// it back, or leaves a row in every later backlog.
    async fn withdrawal_keeps_the_retraction_owed(db: &Database, task_id: &str) {
        let tenant_ctx = TenantContext::default();
        let store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let params = |question: &str| telegram_feedback_params(task_id, question);
        let mut ids = Vec::new();
        let interrupted_item = |id| FeedbackDeliveryBacklogItem {
            org_id: tenant_ctx.org_id().as_str().to_string(),
            id,
            interrupted: true,
        };
        let unclaimed = FeedbackDeliveryPrecondition::Unclaimed;
        let expired = FeedbackDeliveryPrecondition::ClaimExpired;
        let delivered = serde_json::json!({
            "channel": "telegram", "state": "delivered", "platformMessageId": "7001"
        });
        let retracted = serde_json::json!({
            "channel": "telegram", "state": "retracted", "retraction": "deleted"
        });
        let failed = serde_json::json!({ "channel": "telegram", "state": "failed" });
        let uncertain = serde_json::json!({
            "channel": "telegram", "state": "failed", "outcomeUnknown": true
        });

        // 1. Withdrawn while the holder sends: the holder records, retraction owed.
        let in_flight = store.create(&params("Withdrawn mid-send?")).await.unwrap();
        ids.push(in_flight.id);
        let lease = store
            .claim_channel_delivery(in_flight.id, &unclaimed, 600)
            .await
            .unwrap()
            .expect("claimed");
        let withdrawn = store.withdraw_with_channel_delivery(in_flight.id, None).await.unwrap();
        assert_eq!(withdrawn.status, FeedbackStatus::Withdrawn);
        assert_eq!(
            feedback_delivery_state(db, in_flight.id).await,
            ("in_flight".to_string(), Some(lease.clone())),
            "the withdrawal leaves the claim to the holder sending it"
        );
        assert_eq!(
            store.claim_channel_delivery(in_flight.id, &expired, 600).await.unwrap(),
            None,
            "nobody takes a live send's claim, the withdrawal included"
        );
        let recorded = store
            .record_channel_delivery(
                in_flight.id,
                &FeedbackDeliveryPrecondition::Claimed(lease.clone()),
                &delivered,
            )
            .await
            .unwrap()
            .expect("the holder records its delivery");
        assert_eq!(recorded.status, FeedbackStatus::Withdrawn);
        assert_eq!(recorded.channel_delivery.as_ref(), Some(&delivered));
        assert_eq!(
            feedback_delivery_state(db, in_flight.id).await,
            ("in_flight".to_string(), Some(lease.clone())),
            "a live delivery on a withdrawn request stays claimed: its retraction is owed"
        );
        let settled = store
            .record_channel_retraction(in_flight.id, &lease, Some(&retracted))
            .await
            .unwrap()
            .expect("the holder records the retraction");
        assert_eq!(settled.channel_delivery.as_ref(), Some(&retracted));
        assert_eq!(
            feedback_delivery_state(db, in_flight.id).await,
            ("done".to_string(), None)
        );
        assert!(
            store
                .record_channel_retraction(in_flight.id, &lease, Some(&retracted))
                .await
                .unwrap()
                .is_none(),
            "a recorded retraction is final"
        );

        // 2. The holder dies after recording: the expired claim is swept.
        let orphaned = store.create(&params("Holder died?")).await.unwrap();
        ids.push(orphaned.id);
        let short = store
            .claim_channel_delivery(orphaned.id, &unclaimed, -1)
            .await
            .unwrap()
            .expect("claimed");
        store.withdraw_with_channel_delivery(orphaned.id, None).await.unwrap();
        store
            .record_channel_delivery(
                orphaned.id,
                &FeedbackDeliveryPrecondition::Claimed(short),
                &delivered,
            )
            .await
            .unwrap()
            .expect("recorded");
        assert_eq!(
            backlog_among(db, 3_600, &ids).await,
            vec![interrupted_item(orphaned.id)]
        );
        let takeover = store
            .claim_channel_delivery(orphaned.id, &expired, 600)
            .await
            .unwrap()
            .expect("the sweep takes the owed retraction over");
        store
            .record_channel_retraction(orphaned.id, &takeover, None)
            .await
            .unwrap()
            .unwrap();
        assert!(backlog_among(db, 3_600, &ids).await.is_empty());

        // 3. The withdrawal read the row before the send was recorded: a
        //    delivered message and a send of unknown outcome are re-armed, a
        //    definite failure is not.
        for (question, outcome, owed) in [
            ("Stale read?", &delivered, true),
            ("Stale read, unknown outcome?", &uncertain, true),
            ("Stale read, definite failure?", &failed, false),
        ] {
            let stale = store.create(&params(question)).await.unwrap();
            ids.push(stale.id);
            let lease = store
                .claim_channel_delivery(stale.id, &unclaimed, 600)
                .await
                .unwrap()
                .expect("claimed");
            store
                .record_channel_delivery(
                    stale.id,
                    &FeedbackDeliveryPrecondition::Claimed(lease),
                    outcome,
                )
                .await
                .unwrap()
                .expect("recorded while pending");
            assert_eq!(feedback_delivery_state(db, stale.id).await.0, "done");
            store.withdraw_with_channel_delivery(stale.id, None).await.unwrap();
            if !owed {
                assert_eq!(
                    feedback_delivery_state(db, stale.id).await,
                    ("done".to_string(), None),
                    "{question}: a delivery that never reached the channel owes nothing"
                );
                assert!(
                    backlog_among(db, 3_600, &ids).await.is_empty(),
                    "{question}"
                );
                continue;
            }
            assert_eq!(
                feedback_delivery_state(db, stale.id).await,
                (
                    "in_flight".to_string(),
                    Some(OWED_RETRACTION_LEASE.to_string())
                ),
                "{question}: a delivery the withdrawal did not retract is re-armed, already expired"
            );
            assert_eq!(
                backlog_among(db, 3_600, &ids).await,
                vec![interrupted_item(stale.id)],
                "{question}"
            );
            let lease = store
                .claim_channel_delivery(stale.id, &expired, 600)
                .await
                .unwrap()
                .expect("claimable at once");
            store
                .record_channel_retraction(stale.id, &lease, Some(&retracted))
                .await
                .unwrap()
                .unwrap();
        }

        // 4. A sweep cannot close a withdrawn request's interrupted send ...
        let raced = store.create(&params("Raced by the sweep?")).await.unwrap();
        ids.push(raced.id);
        store.claim_channel_delivery(raced.id, &unclaimed, -1).await.unwrap().unwrap();
        store.withdraw_with_channel_delivery(raced.id, None).await.unwrap();
        assert!(
            store
                .record_channel_delivery_unless_withdrawn(raced.id, &expired, &uncertain)
                .await
                .unwrap()
                .is_none(),
            "an interrupted send on a withdrawn request is not closed as a failure"
        );
        assert_eq!(
            backlog_among(db, 3_600, &ids).await,
            vec![interrupted_item(raced.id)]
        );
        let lease = store.claim_channel_delivery(raced.id, &expired, 600).await.unwrap().unwrap();
        store.record_channel_retraction(raced.id, &lease, None).await.unwrap().unwrap();

        // ... but does close an answered request's, which owes nothing; left
        //     behind, its expired claim would be in every later backlog.
        let answered = store.create(&params("Answered meanwhile?")).await.unwrap();
        ids.push(answered.id);
        store
            .claim_channel_delivery(answered.id, &unclaimed, -1)
            .await
            .unwrap()
            .unwrap();
        store.respond(answered.id, serde_json::json!("yes"), None, None).await.unwrap();
        store
            .record_channel_delivery_unless_withdrawn(answered.id, &expired, &uncertain)
            .await
            .unwrap()
            .expect("an answered request's interrupted send is recorded");
        assert_eq!(
            feedback_delivery_state(db, answered.id).await,
            ("done".to_string(), None)
        );
        assert!(backlog_among(db, 3_600, &ids).await.is_empty());

        // 5. A retraction that failed transiently stays owed until its retry
        //    time -- from the withdrawal itself and from a claim alike.
        let mut failing = delivered.clone();
        failing["error"] = serde_json::json!("retraction failed (attempt 1; it is retried)");
        failing["retractionAttempts"] = serde_json::json!(1);
        let unreachable = store.create(&params("Telegram down at withdrawal?")).await.unwrap();
        ids.push(unreachable.id);
        let lease = store
            .claim_channel_delivery(unreachable.id, &unclaimed, 600)
            .await
            .unwrap()
            .unwrap();
        store
            .record_channel_delivery(
                unreachable.id,
                &FeedbackDeliveryPrecondition::Claimed(lease),
                &delivered,
            )
            .await
            .unwrap()
            .unwrap();
        let withdrawn = store
            .withdraw_with_retraction_retry(unreachable.id, &failing, 3_600)
            .await
            .unwrap();
        assert_eq!(withdrawn.status, FeedbackStatus::Withdrawn);
        assert_eq!(withdrawn.channel_delivery.as_ref(), Some(&failing));
        let (state, retry_at) = feedback_delivery_state(db, unreachable.id).await;
        assert_eq!(state, "in_flight", "the failed retraction stays owed");
        assert!(
            backlog_among(db, 3_600, &ids).await.is_empty(),
            "until its retry time"
        );
        assert_eq!(
            store.claim_channel_delivery(unreachable.id, &expired, 600).await.unwrap(),
            None,
            "nobody retries it early"
        );
        // The retry time passes; the sweep claims it and fails again.
        assert!(
            store
                .defer_channel_delivery(
                    unreachable.id,
                    &FeedbackDeliveryPrecondition::Claimed(retry_at.expect("a retry time")),
                    -1,
                )
                .await
                .unwrap()
        );
        assert_eq!(
            backlog_among(db, 3_600, &ids).await,
            vec![interrupted_item(unreachable.id)]
        );
        let lease = store
            .claim_channel_delivery(unreachable.id, &expired, 600)
            .await
            .unwrap()
            .unwrap();
        let mut failing_again = failing.clone();
        failing_again["retractionAttempts"] = serde_json::json!(2);
        assert!(
            store
                .retry_channel_retraction(unreachable.id, "not-the-lease", &failing_again, 120)
                .await
                .unwrap()
                .is_none(),
            "only the claim's holder schedules the retry"
        );
        let retrying = store
            .retry_channel_retraction(unreachable.id, &lease, &failing_again, 120)
            .await
            .unwrap()
            .expect("the holder schedules the retry");
        assert_eq!(retrying.channel_delivery.as_ref(), Some(&failing_again));
        let (state, retry_at) = feedback_delivery_state(db, unreachable.id).await;
        assert_eq!(state, "in_flight");
        assert_ne!(
            retry_at.as_deref(),
            Some(lease.as_str()),
            "the claim is released"
        );
        assert!(backlog_among(db, 3_600, &ids).await.is_empty());
        assert!(
            store
                .record_channel_retraction(unreachable.id, &lease, Some(&retracted))
                .await
                .unwrap()
                .is_none(),
            "a released claim records nothing"
        );
    }

    #[tokio::test]
    async fn test_a_withdrawal_during_an_in_flight_send_keeps_the_retraction_owed() {
        let db = setup_test_db().await;
        insert_test_task(&db, "test-task").await;
        withdrawal_keeps_the_retraction_owed(&db, "test-task").await;
    }

    /// [`withdrawal_keeps_the_retraction_owed`] on PostgreSQL, whose SQL
    /// differs: the owed-retraction predicate reads the JSONB delivery with
    /// `->>`, and the timestamps are database time rendered as text.
    #[tokio::test]
    async fn test_a_withdrawal_during_an_in_flight_send_keeps_the_retraction_owed_on_postgres() {
        let db = package_postgres().await;
        let task_id = format!("owed-retraction-{}", uuid::Uuid::new_v4());
        insert_test_task(&db, &task_id).await;
        withdrawal_keeps_the_retraction_owed(&db, &task_id).await;
        db.close().await;
    }

    /// A delivery a sweep could not plan is deferred, not settled: it keeps
    /// its state, nothing is recorded on it, and the backlog skips it until
    /// its retry time -- from `pending` and from an expired claim alike --
    /// so an unreachable channel store is retried at that pace, not on every
    /// pass. Fails if a deferral records an outcome or leaves the row in the
    /// next pass's backlog.
    async fn deferred_delivery_waits_for_its_retry_time(db: &Database, task_id: &str) {
        let tenant_ctx = TenantContext::default();
        let store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let params = telegram_feedback_params(task_id, "Deferred?");
        let unclaimed = FeedbackDeliveryPrecondition::Unclaimed;
        let expired = FeedbackDeliveryPrecondition::ClaimExpired;

        let pending = store.create(&params).await.unwrap();
        let ids = [pending.id];
        assert_eq!(backlog_among(db, -1, &ids).await.len(), 1);
        assert!(store.defer_channel_delivery(pending.id, &unclaimed, 3_600).await.unwrap());
        assert!(
            backlog_among(db, -1, &ids).await.is_empty(),
            "deferred until its retry time"
        );
        let (state, _) = feedback_delivery_state(db, pending.id).await;
        assert_eq!(state, "pending");
        assert!(store.get(pending.id).await.unwrap().unwrap().channel_delivery.is_none());
        // Its retry time passes: back in the backlog, and claimable.
        assert!(store.defer_channel_delivery(pending.id, &unclaimed, -1).await.unwrap());
        assert_eq!(backlog_among(db, -1, &ids).await.len(), 1);
        assert!(
            store
                .claim_channel_delivery(pending.id, &unclaimed, 600)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            !store.defer_channel_delivery(pending.id, &unclaimed, 3_600).await.unwrap(),
            "a claimed delivery is not deferred as unclaimed"
        );

        let interrupted = store.create(&params).await.unwrap();
        let ids = [interrupted.id];
        store
            .claim_channel_delivery(interrupted.id, &unclaimed, -1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(backlog_among(db, -1, &ids).await.len(), 1);
        assert!(store.defer_channel_delivery(interrupted.id, &expired, 3_600).await.unwrap());
        assert!(
            backlog_among(db, -1, &ids).await.is_empty(),
            "a deferred interrupted send waits too"
        );
        assert_eq!(
            feedback_delivery_state(db, interrupted.id).await.0,
            "in_flight"
        );
        assert_eq!(
            store.claim_channel_delivery(interrupted.id, &expired, 600).await.unwrap(),
            None,
            "nor can it be taken over before its retry time"
        );
    }

    #[tokio::test]
    async fn test_a_deferred_feedback_delivery_waits_for_its_retry_time() {
        let db = setup_test_db().await;
        insert_test_task(&db, "test-task").await;
        deferred_delivery_waits_for_its_retry_time(&db, "test-task").await;
    }

    /// [`deferred_delivery_waits_for_its_retry_time`] on PostgreSQL.
    #[tokio::test]
    async fn test_a_deferred_feedback_delivery_waits_for_its_retry_time_on_postgres() {
        let db = package_postgres().await;
        let task_id = format!("deferred-delivery-{}", uuid::Uuid::new_v4());
        insert_test_task(&db, &task_id).await;
        deferred_delivery_waits_for_its_retry_time(&db, &task_id).await;
        db.close().await;
    }

    #[tokio::test]
    async fn test_feedback_request_list_by_task() {
        let db = setup_test_db().await;

        // Create tasks first (required for foreign key constraint)
        insert_test_task(&db, "task-1").await;
        insert_test_task(&db, "task-2").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);

        // Create feedback for task 1
        feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "task-1".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Task 1 Question 1".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();
        feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "task-1".to_string(),
                feedback_type: FeedbackType::Confirmation,
                question: "Task 1 Question 2".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        // Create feedback for task 2
        feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "task-2".to_string(),
                feedback_type: FeedbackType::Options,
                question: "Task 2 Question 1".to_string(),
                options: Some(serde_json::json!([{"id": "a", "label": "A"}])),
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        // List feedback for task 1
        let task1_feedback = feedback_store.list_by_task("task-1").await.unwrap();
        assert_eq!(task1_feedback.len(), 2);

        // List feedback for task 2
        let task2_feedback = feedback_store.list_by_task("task-2").await.unwrap();
        assert_eq!(task2_feedback.len(), 1);
    }

    #[tokio::test]
    async fn test_feedback_request_list_pending() {
        let db = setup_test_db().await;

        // Create task first (required for foreign key constraint)
        insert_test_task(&db, "test-task").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);

        // Create multiple feedback requests
        let fb1 = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Pending question 1".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();
        let fb2 = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Pending question 2".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();
        feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Question 3".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        // Respond to fb1 and withdraw fb2
        feedback_store
            .respond(fb1.id, serde_json::json!("answer"), None, None)
            .await
            .unwrap();
        feedback_store.withdraw(fb2.id).await.unwrap();

        // List pending - should only get 1
        let pending = feedback_store.list_pending_by_task("test-task").await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].question, "Question 3");
    }

    #[tokio::test]
    async fn test_feedback_request_filter() {
        let db = setup_test_db().await;

        // Create tasks first (required for foreign key constraint)
        insert_test_task(&db, "task-1").await;
        insert_test_task(&db, "task-2").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);

        // Create various feedback requests
        feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "task-1".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Q1".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();
        let fb2 = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "task-2".to_string(),
                feedback_type: FeedbackType::Options,
                question: "Q2".to_string(),
                options: Some(serde_json::json!([])),
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();
        feedback_store
            .respond(fb2.id, serde_json::json!("a"), None, None)
            .await
            .unwrap();

        // Filter by task_id
        let filter = FeedbackRequestFilter {
            task_id: Some("task-1".to_string()),
            ..Default::default()
        };
        let results = feedback_store.list(&filter).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].task_id, "task-1".to_string());

        // Filter by status
        let filter = FeedbackRequestFilter {
            status: Some(FeedbackStatus::Answered),
            ..Default::default()
        };
        let results = feedback_store.list(&filter).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].question, "Q2");

        // Filter by feedback_type
        let filter = FeedbackRequestFilter {
            feedback_type: Some(FeedbackType::Question),
            ..Default::default()
        };
        let results = feedback_store.list(&filter).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].question, "Q1");
    }

    #[tokio::test]
    async fn test_feedback_request_delete() {
        let db = setup_test_db().await;

        // Create task first (required for foreign key constraint)
        insert_test_task(&db, "test-task").await;

        let tenant_ctx = TenantContext::default();
        let feedback_store = FeedbackRequestStore::new(db.pool(), &tenant_ctx);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                questions: None,
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "To be deleted".to_string(),
                options: None,
                attachments: None,
                context: None,
                session_id: None,
                content_dir: None,
                timeout: None,
                expires_at: None,
                origin: None,
            })
            .await
            .unwrap();

        // Verify it exists
        assert!(feedback_store.get(feedback.id).await.unwrap().is_some());

        // Delete it
        feedback_store.delete(feedback.id).await.unwrap();

        // Verify it's gone
        assert!(feedback_store.get(feedback.id).await.unwrap().is_none());
    }

    #[test]
    fn test_feedback_record_is_terminal() {
        let record = FeedbackRequestRecord {
            tags: Vec::new(),
            questions: None,
            id: FeedbackRequestId(1),
            task_id: "test-task".to_string(),
            feedback_type: FeedbackType::Question,
            question: "test".to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: None,
            content_dir: None,
            timeout: None,
            status: FeedbackStatus::Pending,
            response: None,
            response_comment: None,
            created_at: "2025-01-01".to_string(),
            updated_at: "2025-01-01".to_string(),
            expires_at: None,
            responder_user_id: None,
            answered_at: None,
            delivery_operation_id: None,
            delivery_operation_state: None,
            origin: None,
            channel_delivery: None,
            relayed_from: None,
            exploration: None,
            reframes: None,
        };

        assert!(!record.is_terminal());
        assert!(record.is_pending());

        let mut answered = record.clone();
        answered.status = FeedbackStatus::Answered;
        assert!(answered.is_terminal());
        assert!(!answered.is_pending());

        let mut expired = record.clone();
        expired.status = FeedbackStatus::Expired;
        assert!(expired.is_terminal());

        let mut withdrawn = record.clone();
        withdrawn.status = FeedbackStatus::Withdrawn;
        assert!(withdrawn.is_terminal());
    }

    // =========================================================================
    // AuditEventType tests
    // =========================================================================

    #[test]
    fn test_audit_event_type_display() {
        assert_eq!(
            AuditEventType::FsAccessDecision.to_string(),
            "fs_access_decision"
        );
        assert_eq!(AuditEventType::ProcessExec.to_string(), "process_exec");
        assert_eq!(AuditEventType::NetworkAccess.to_string(), "network_access");
        assert_eq!(
            AuditEventType::Other("custom".to_string()).to_string(),
            "custom"
        );
    }

    #[test]
    fn test_audit_event_type_from_str() {
        assert_eq!(
            AuditEventType::from_str("fs_access_decision").unwrap(),
            AuditEventType::FsAccessDecision
        );
        assert_eq!(
            AuditEventType::from_str("PROCESS_EXEC").unwrap(),
            AuditEventType::ProcessExec
        );
        assert_eq!(
            AuditEventType::from_str("network_access").unwrap(),
            AuditEventType::NetworkAccess
        );
        // Unknown types become Other
        assert_eq!(
            AuditEventType::from_str("unknown_type").unwrap(),
            AuditEventType::Other("unknown_type".to_string())
        );
    }

    // =========================================================================
    // FsOperation tests
    // =========================================================================

    #[test]
    fn test_fs_operation_display() {
        assert_eq!(FsOperation::Read.to_string(), "read");
        assert_eq!(FsOperation::Write.to_string(), "write");
        assert_eq!(FsOperation::Execute.to_string(), "execute");
        assert_eq!(FsOperation::Delete.to_string(), "delete");
        assert_eq!(FsOperation::Create.to_string(), "create");
        assert_eq!(
            FsOperation::Other("custom".to_string()).to_string(),
            "custom"
        );
    }

    #[test]
    fn test_fs_operation_from_str() {
        assert_eq!(FsOperation::from_str("read").unwrap(), FsOperation::Read);
        assert_eq!(FsOperation::from_str("WRITE").unwrap(), FsOperation::Write);
        assert_eq!(
            FsOperation::from_str("Execute").unwrap(),
            FsOperation::Execute
        );
        // Unknown operations become Other
        assert_eq!(
            FsOperation::from_str("chmod").unwrap(),
            FsOperation::Other("chmod".to_string())
        );
    }

    // =========================================================================
    // AuditEventRecord tests
    // =========================================================================

    #[test]
    fn test_audit_event_record_is_denied() {
        let allowed_event = AuditEventRecord {
            id: AuditEventId(1),
            session_id: Some("session-1".to_string()),
            timestamp: 1234567890,
            event_type: AuditEventType::FsAccessDecision,
            path: "/home/user/file.txt".to_string(),
            operation: FsOperation::Read,
            pid: 1234,
            allowed: true,
            reason: None,
            details: None,
            created_at: "2025-01-01T00:00:00Z".to_string(),
        };
        assert!(!allowed_event.is_denied());

        let denied_event = AuditEventRecord {
            allowed: false,
            reason: Some("Policy denied".to_string()),
            ..allowed_event.clone()
        };
        assert!(denied_event.is_denied());
    }

    #[test]
    fn test_audit_event_record_summary() {
        let event = AuditEventRecord {
            id: AuditEventId(1),
            session_id: Some("session-1".to_string()),
            timestamp: 1234567890,
            event_type: AuditEventType::FsAccessDecision,
            path: "/etc/passwd".to_string(),
            operation: FsOperation::Read,
            pid: 5678,
            allowed: false,
            reason: Some("Blacklisted path".to_string()),
            details: None,
            created_at: "2025-01-01T00:00:00Z".to_string(),
        };

        let summary = event.summary();
        assert!(summary.contains("DENIED"));
        assert!(summary.contains("/etc/passwd"));
        assert!(summary.contains("read"));
        assert!(summary.contains("5678"));
    }

    // =========================================================================
    // AuditEventStore tests
    // =========================================================================

    #[tokio::test]
    async fn test_audit_event_create_and_get() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);
        let event = audit_store
            .create(&CreateAuditEventParams {
                session_id: Some("session-1".to_string()),
                timestamp: 1234567890,
                event_type: AuditEventType::FsAccessDecision,
                path: "/home/user/file.txt".to_string(),
                operation: FsOperation::Read,
                pid: 1234,
                allowed: true,
                reason: None,
                details: Some(serde_json::json!({"extra": "data"})),
            })
            .await
            .unwrap();

        assert_eq!(event.session_id, Some("session-1".to_string()));
        assert_eq!(event.timestamp, 1234567890);
        assert_eq!(event.event_type, AuditEventType::FsAccessDecision);
        assert_eq!(event.path, "/home/user/file.txt");
        assert_eq!(event.operation, FsOperation::Read);
        assert_eq!(event.pid, 1234);
        assert!(event.allowed);
        assert!(event.reason.is_none());
        assert!(event.details.is_some());

        // Verify we can retrieve it
        let retrieved = audit_store.get(event.id).await.unwrap().unwrap();
        assert_eq!(retrieved.id, event.id);
        assert_eq!(retrieved.path, event.path);
    }

    #[tokio::test]
    async fn test_audit_event_create_denied() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);
        let event = audit_store
            .create(&CreateAuditEventParams {
                session_id: Some("session-1".to_string()),
                timestamp: 1234567890,
                event_type: AuditEventType::FsAccessDecision,
                path: "/etc/shadow".to_string(),
                operation: FsOperation::Read,
                pid: 1234,
                allowed: false,
                reason: Some("Blacklisted path".to_string()),
                details: None,
            })
            .await
            .unwrap();

        assert!(!event.allowed);
        assert!(event.is_denied());
        assert_eq!(event.reason, Some("Blacklisted path".to_string()));
    }

    #[tokio::test]
    async fn test_audit_event_create_batch() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);
        let events = vec![
            CreateAuditEventParams {
                session_id: Some("session-1".to_string()),
                timestamp: 1000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/file1".to_string(),
                operation: FsOperation::Read,
                pid: 100,
                allowed: true,
                reason: None,
                details: None,
            },
            CreateAuditEventParams {
                session_id: Some("session-1".to_string()),
                timestamp: 2000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/file2".to_string(),
                operation: FsOperation::Write,
                pid: 100,
                allowed: false,
                reason: Some("Read-only".to_string()),
                details: None,
            },
            CreateAuditEventParams {
                session_id: Some("session-1".to_string()),
                timestamp: 3000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/file3".to_string(),
                operation: FsOperation::Execute,
                pid: 100,
                allowed: true,
                reason: None,
                details: None,
            },
        ];

        let count = audit_store.create_batch(&events).await.unwrap();
        assert_eq!(count, 3);

        // Verify all events were created
        let all_events = audit_store.list_by_session("session-1").await.unwrap();
        assert_eq!(all_events.len(), 3);
    }

    #[tokio::test]
    async fn test_audit_event_list_by_session() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        // Create events for two sessions
        for i in 0..3 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-1".to_string()),
                    timestamp: 1000 + i,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/file{}", i),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: true,
                    reason: None,
                    details: None,
                })
                .await
                .unwrap();
        }
        for i in 0..2 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-2".to_string()),
                    timestamp: 2000 + i,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/other{}", i),
                    operation: FsOperation::Write,
                    pid: 200,
                    allowed: false,
                    reason: Some("Denied".to_string()),
                    details: None,
                })
                .await
                .unwrap();
        }

        let session1_events = audit_store.list_by_session("session-1").await.unwrap();
        assert_eq!(session1_events.len(), 3);
        for event in &session1_events {
            assert_eq!(event.session_id, Some("session-1".to_string()));
        }

        let session2_events = audit_store.list_by_session("session-2").await.unwrap();
        assert_eq!(session2_events.len(), 2);
    }

    #[tokio::test]
    async fn test_audit_event_filter_by_type() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        audit_store
            .create(&CreateAuditEventParams {
                session_id: None,
                timestamp: 1000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/file".to_string(),
                operation: FsOperation::Read,
                pid: 100,
                allowed: true,
                reason: None,
                details: None,
            })
            .await
            .unwrap();
        audit_store
            .create(&CreateAuditEventParams {
                session_id: None,
                timestamp: 2000,
                event_type: AuditEventType::ProcessExec,
                path: "/bin/ls".to_string(),
                operation: FsOperation::Execute,
                pid: 100,
                allowed: true,
                reason: None,
                details: None,
            })
            .await
            .unwrap();

        let filter = AuditEventFilter {
            event_type: Some(AuditEventType::FsAccessDecision),
            ..Default::default()
        };
        let results = audit_store.list(&filter).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].event_type, AuditEventType::FsAccessDecision);
    }

    #[tokio::test]
    async fn test_audit_event_filter_denied_only() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        // Create some allowed and denied events
        for i in 0..5 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: None,
                    timestamp: 1000 + i,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/file{}", i),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: i % 2 == 0, // 0, 2, 4 allowed; 1, 3 denied
                    reason: if i % 2 != 0 {
                        Some("Denied".to_string())
                    } else {
                        None
                    },
                    details: None,
                })
                .await
                .unwrap();
        }

        let filter = AuditEventFilter {
            denied_only: true,
            ..Default::default()
        };
        let results = audit_store.list(&filter).await.unwrap();
        assert_eq!(results.len(), 2);
        for event in &results {
            assert!(event.is_denied());
        }
    }

    #[tokio::test]
    async fn test_audit_event_filter_path_prefix() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        audit_store
            .create(&CreateAuditEventParams {
                session_id: None,
                timestamp: 1000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/home/user/file.txt".to_string(),
                operation: FsOperation::Read,
                pid: 100,
                allowed: true,
                reason: None,
                details: None,
            })
            .await
            .unwrap();
        audit_store
            .create(&CreateAuditEventParams {
                session_id: None,
                timestamp: 2000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/home/user/subdir/other.txt".to_string(),
                operation: FsOperation::Write,
                pid: 100,
                allowed: true,
                reason: None,
                details: None,
            })
            .await
            .unwrap();
        audit_store
            .create(&CreateAuditEventParams {
                session_id: None,
                timestamp: 3000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/etc/passwd".to_string(),
                operation: FsOperation::Read,
                pid: 100,
                allowed: false,
                reason: Some("Denied".to_string()),
                details: None,
            })
            .await
            .unwrap();

        let filter = AuditEventFilter {
            path_prefix: Some("/home/user".to_string()),
            ..Default::default()
        };
        let results = audit_store.list(&filter).await.unwrap();
        assert_eq!(results.len(), 2);
        for event in &results {
            assert!(event.path.starts_with("/home/user"));
        }
    }

    #[tokio::test]
    async fn test_audit_event_filter_timestamp_range() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        for i in 0..10 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: None,
                    timestamp: 1000 + i * 100,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/file{}", i),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: true,
                    reason: None,
                    details: None,
                })
                .await
                .unwrap();
        }

        let filter = AuditEventFilter {
            timestamp_start: Some(1300),
            timestamp_end: Some(1600),
            ..Default::default()
        };
        let results = audit_store.list(&filter).await.unwrap();
        // Timestamps 1300, 1400, 1500, 1600 = 4 events
        assert_eq!(results.len(), 4);
        for event in &results {
            assert!(event.timestamp >= 1300 && event.timestamp <= 1600);
        }
    }

    #[tokio::test]
    async fn test_audit_event_stats() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        // Create events: 5 allowed, 3 denied (2 for /etc/shadow, 1 for /etc/passwd)
        for i in 0..5 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-1".to_string()),
                    timestamp: 1000 + i,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/home/user/file{}", i),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: true,
                    reason: None,
                    details: None,
                })
                .await
                .unwrap();
        }
        for _ in 0..2 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-1".to_string()),
                    timestamp: 2000,
                    event_type: AuditEventType::FsAccessDecision,
                    path: "/etc/shadow".to_string(),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: false,
                    reason: Some("Blacklisted".to_string()),
                    details: None,
                })
                .await
                .unwrap();
        }
        audit_store
            .create(&CreateAuditEventParams {
                session_id: Some("session-1".to_string()),
                timestamp: 3000,
                event_type: AuditEventType::FsAccessDecision,
                path: "/etc/passwd".to_string(),
                operation: FsOperation::Read,
                pid: 100,
                allowed: false,
                reason: Some("Blacklisted".to_string()),
                details: None,
            })
            .await
            .unwrap();

        let stats = audit_store.stats_by_session("session-1").await.unwrap();
        assert_eq!(stats.total_events, 8);
        assert_eq!(stats.allowed_events, 5);
        assert_eq!(stats.denied_events, 3);
        assert!(!stats.top_denied_paths.is_empty());
        // /etc/shadow should be first (2 denials)
        assert_eq!(stats.top_denied_paths[0].0, "/etc/shadow");
        assert_eq!(stats.top_denied_paths[0].1, 2);
    }

    #[tokio::test]
    async fn test_audit_event_delete_by_session() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        // Create events for two sessions
        for i in 0..3 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-1".to_string()),
                    timestamp: 1000 + i,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/file{}", i),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: true,
                    reason: None,
                    details: None,
                })
                .await
                .unwrap();
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: Some("session-2".to_string()),
                    timestamp: 2000 + i,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/other{}", i),
                    operation: FsOperation::Write,
                    pid: 200,
                    allowed: true,
                    reason: None,
                    details: None,
                })
                .await
                .unwrap();
        }

        // Delete session-1 events
        let deleted = audit_store.delete_by_session("session-1").await.unwrap();
        assert_eq!(deleted, 3);

        // Verify session-1 events are gone
        let session1_events = audit_store.list_by_session("session-1").await.unwrap();
        assert!(session1_events.is_empty());

        // Verify session-2 events remain
        let session2_events = audit_store.list_by_session("session-2").await.unwrap();
        assert_eq!(session2_events.len(), 3);
    }

    #[tokio::test]
    async fn test_audit_event_delete_older_than() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        // Create events with different timestamps
        for i in 0..10 {
            audit_store
                .create(&CreateAuditEventParams {
                    session_id: None,
                    timestamp: 1000 + i * 100,
                    event_type: AuditEventType::FsAccessDecision,
                    path: format!("/file{}", i),
                    operation: FsOperation::Read,
                    pid: 100,
                    allowed: true,
                    reason: None,
                    details: None,
                })
                .await
                .unwrap();
        }

        // Delete events older than timestamp 1500
        let deleted = audit_store.delete_older_than(1500).await.unwrap();
        // Events with timestamps 1000, 1100, 1200, 1300, 1400 = 5 events deleted
        assert_eq!(deleted, 5);

        // Verify remaining events
        let remaining = audit_store.list(&AuditEventFilter::default()).await.unwrap();
        assert_eq!(remaining.len(), 5);
        for event in &remaining {
            assert!(event.timestamp >= 1500);
        }
    }

    #[tokio::test]
    async fn test_audit_event_without_session_id() {
        let db = setup_test_db().await;

        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);
        let event = audit_store
            .create(&CreateAuditEventParams {
                session_id: None, // No session ID
                timestamp: 1234567890,
                event_type: AuditEventType::FsAccessDecision,
                path: "/standalone/file.txt".to_string(),
                operation: FsOperation::Read,
                pid: 1234,
                allowed: true,
                reason: None,
                details: None,
            })
            .await
            .unwrap();

        assert!(event.session_id.is_none());

        // Can still retrieve it
        let retrieved = audit_store.get(event.id).await.unwrap().unwrap();
        assert!(retrieved.session_id.is_none());
    }

    // =========================================================================
    // M2: Multi-Tenant Schema Integration Tests
    // =========================================================================

    /// M2 Integration Test: Unified schema applies correctly to SQLite
    /// Verifies that all 11 tables are created with org_id columns and correct constraints.
    #[tokio::test]
    async fn test_unified_schema_sqlite() {
        let db = setup_test_db().await;
        let pool = db.pool();

        // Verify tenants table exists with all columns
        let row = sqlx::query("SELECT id, name, slug, status FROM orgs WHERE id = ?")
            .bind("00000000-0000-0000-0000-000000000000")
            .fetch_one(pool)
            .await
            .expect("Failed to query tenants table");

        let org_id: String = row.try_get(0).unwrap();
        assert_eq!(org_id, "00000000-0000-0000-0000-000000000000");

        // Verify all tables have org_id column by querying their schemas
        let tables_with_tenant_id = vec![
            "repos",
            "workspaces",
            "agents",
            "runtimes",
            "tasks",
            "sessions",
            "drafts",
            "events",
            "fs_snapshots",
            "feedback_requests",
            "audit_events",
        ];

        for table_name in tables_with_tenant_id {
            // SQLite: query sqlite_master to check for org_id column
            let result = sqlx::query(&format!(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='{}'",
                table_name
            ))
            .fetch_one(pool)
            .await
            .unwrap_or_else(|e| panic!("Failed to query schema for table {}: {}", table_name, e));

            let sql: String = result.try_get(0).unwrap();
            assert!(
                sql.contains("org_id"),
                "Table {} should have org_id column",
                table_name
            );
        }
    }

    /// M2 Integration Test: All org_id columns reference tenants(id)
    /// Verifies foreign key constraints are properly defined.
    ///
    /// Note: Due to SQLite limitations, REFERENCES constraints cannot be added via
    /// ALTER TABLE with DEFAULT values. This test verifies that org_id columns
    /// exist and can be queried, but does not enforce FK constraints at the DB level
    /// for migrated tables. New tables created from scratch will have FK constraints.
    #[tokio::test]
    async fn test_tenant_id_foreign_keys() {
        let db = setup_test_db().await;
        let pool = db.pool();

        // Verify that we can insert a task with a valid org_id (the default tenant)
        let result = sqlx::query(
            "INSERT INTO tasks (id, org_id, prompt, status, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind("test-task-valid-tenant")
        .bind("00000000-0000-0000-0000-000000000000") // Default tenant
        .bind("Test prompt")
        .bind("pending")
        .bind("2024-01-01T00:00:00Z")
        .bind("2024-01-01T00:00:00Z")
        .execute(pool)
        .await;

        assert!(
            result.is_ok(),
            "Inserting a task with valid org_id should succeed"
        );

        // Note: We cannot test FK constraint violations in migrated tables due to
        // SQLite limitations. FK constraints will be enforced in M3 when we add
        // application-level validation via TenantContext.
    }

    /// M2 Integration Test: Inserting rows without org_id fails
    /// Verifies NOT NULL constraint is enforced on org_id columns.
    #[tokio::test]
    async fn test_tenant_id_not_null_enforced() {
        let db = setup_test_db().await;
        let pool = db.pool();

        // Try to insert a task without org_id (should fail due to NOT NULL constraint)
        // Note: We can't actually omit the column in a raw INSERT, so we try NULL
        let result = sqlx::query(
            "INSERT INTO tasks (id, org_id, prompt, status, created_at, updated_at)
             VALUES (?, NULL, ?, ?, ?, ?)",
        )
        .bind("test-task-null-tenant")
        .bind("Test prompt")
        .bind("pending")
        .bind("2024-01-01T00:00:00Z")
        .bind("2024-01-01T00:00:00Z")
        .execute(pool)
        .await;

        assert!(
            result.is_err(),
            "Inserting a task with NULL org_id should fail due to NOT NULL constraint"
        );

        let err_msg = result.unwrap_err().to_string().to_lowercase();
        assert!(
            err_msg.contains("not null") || err_msg.contains("constraint"),
            "Error should be a NOT NULL constraint violation, got: {}",
            err_msg
        );
    }

    /// M2 Integration Test: Composite indexes on org_id exist
    /// Verifies performance indexes for tenant-scoped queries are created.
    #[tokio::test]
    async fn test_tenant_id_indexes_exist() {
        let db = setup_test_db().await;
        let pool = db.pool();

        // Query sqlite_master to get all indexes
        let rows = sqlx::query("SELECT name, tbl_name, sql FROM sqlite_master WHERE type='index'")
            .fetch_all(pool)
            .await
            .expect("Failed to query indexes");

        // Expected tenant-related indexes
        let expected_indexes = vec![
            ("idx_repos_tenant", "repos"),
            ("idx_workspaces_tenant", "workspaces"),
            ("idx_agents_tenant", "agents"),
            ("idx_runtimes_tenant", "runtimes"),
            ("idx_tasks_tenant", "tasks"),
            ("idx_tasks_tenant_status", "tasks"),
            ("idx_sessions_tenant", "sessions"),
            ("idx_sessions_tenant_status", "sessions"),
            ("idx_drafts_tenant", "drafts"),
            ("idx_events_tenant", "events"),
            ("idx_fs_snapshots_tenant", "fs_snapshots"),
            ("idx_feedback_requests_tenant", "feedback_requests"),
            ("idx_audit_events_tenant", "audit_events"),
        ];

        for (index_name, table_name) in expected_indexes {
            let found = rows.iter().any(|row| {
                let name: String = row.try_get(0).unwrap_or_default();
                let tbl: String = row.try_get(1).unwrap_or_default();
                name == index_name && tbl == table_name
            });

            assert!(
                found,
                "Index {} should exist on table {}",
                index_name, table_name
            );
        }
    }

    /// M2 Integration Test: Default tenant (tenant zero) exists after migration
    /// Verifies the bootstrap tenant for single-user mode is created.
    #[tokio::test]
    async fn test_default_tenant_bootstrap() {
        let db = setup_test_db().await;
        let pool = db.pool();

        // Query for the default tenant
        let row = sqlx::query("SELECT id, name, slug, status FROM orgs WHERE id = ?")
            .bind("00000000-0000-0000-0000-000000000000")
            .fetch_optional(pool)
            .await
            .expect("Failed to query default tenant");

        assert!(row.is_some(), "Default tenant should exist after migration");

        let row = row.unwrap();
        let id: String = row.try_get(0).unwrap();
        let name: String = row.try_get(1).unwrap();
        let slug: String = row.try_get(2).unwrap();
        let status: String = row.try_get(3).unwrap();

        assert_eq!(id, "00000000-0000-0000-0000-000000000000");
        assert_eq!(name, "Default");
        assert_eq!(slug, "default");
        assert_eq!(status, "active");

        // Verify we can insert records using the default tenant
        let tenant_ctx = TenantContext::default();
        let task_store = TaskStore::new(pool, &tenant_ctx);
        let _task = task_store
            .create(&CreateTaskParams {
                id: Some(TaskId("test-task-default-tenant".to_string())),
                prompt: "Test with default tenant".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .expect("Should be able to create task with default tenant");

        // Verify the task was created with the default org_id
        let row = sqlx::query("SELECT org_id FROM tasks WHERE id = ?")
            .bind("test-task-default-tenant")
            .fetch_one(pool)
            .await
            .expect("Failed to query task org_id");

        let org_id: String = row.try_get(0).unwrap();
        assert_eq!(
            org_id, "00000000-0000-0000-0000-000000000000",
            "Task should be created with default org_id"
        );
    }
}

// =============================================================================
// Repository Catalog Types
// =============================================================================

/// Database model for repository catalog entries.
///
/// Represents a discovered repository in the catalog with metadata.
/// This is the database representation - convert to/from ah_core::RepositoryInfo
/// for external use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepositoryCatalogRecord {
    pub id: String,
    pub name: String,
    pub path: String,
    pub remote_url: Option<String>,
    pub current_branch: Option<String>,
    pub vcs_type: String,
    pub last_accessed: i64,
    pub state: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Database model for repository metadata entries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepositoryMetadataRecord {
    pub repo_id: String,
    pub key: String,
    pub value: String,
}

/// Store for repository catalog operations.
///
/// Provides CRUD operations for the repository catalog and metadata tables.
/// All operations are automatically scoped to the tenant specified in TenantContext.
///
/// # Example
///
/// ```no_run
/// use ah_local_db::connection::Database;
/// use ah_local_db::models::RepositoryCatalogStore;
/// use ah_local_db::tenant::TenantContext;
///
/// # async fn example() -> ah_local_db::Result<()> {
/// let db = Database::open_in_memory().await?;
/// let tenant = TenantContext::default();
/// let store = RepositoryCatalogStore::new(db.pool(), &tenant);
///
/// // Insert a repository
/// let repo = ah_local_db::models::RepositoryCatalogRecord {
///     id: "repo-123".to_string(),
///     name: "My Repo".to_string(),
///     path: "/path/to/repo".to_string(),
///     remote_url: Some("https://github.com/user/repo.git".to_string()),
///     current_branch: Some("main".to_string()),
///     vcs_type: "git".to_string(),
///     last_accessed: 1234567890,
///     state: "healthy".to_string(),
///     created_at: 1234567890,
///     updated_at: 1234567890,
/// };
/// store.insert(&repo).await?;
///
/// // Query by path
/// let found = store.get_by_path("/path/to/repo").await?;
/// # Ok(())
/// # }
/// ```
pub struct RepositoryCatalogStore<'a> {
    pool: &'a AnyPool,
    tenant: &'a crate::tenant::TenantContext,
    /// Active team sub-scope (Org-Team OT4). See [`TaskStore::with_team`].
    team: Option<crate::tenant::TeamId>,
}

impl<'a> RepositoryCatalogStore<'a> {
    /// Create a new RepositoryCatalogStore with the given pool and tenant context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            tenant,
            team: None,
        }
    }

    /// Refine this store to an active team sub-scope (Org-Team OT4).
    pub fn with_team(mut self, team: Option<crate::tenant::TeamId>) -> Self {
        self.team = team;
        self
    }

    /// Helper to map a row to RepositoryCatalogRecord
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<RepositoryCatalogRecord> {
        Ok(RepositoryCatalogRecord {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            path: row.try_get("path")?,
            remote_url: row.try_get("remote_url")?,
            current_branch: row.try_get("current_branch")?,
            vcs_type: row.try_get("vcs_type")?,
            last_accessed: row.try_get("last_accessed")?,
            state: row.try_get("state")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// Insert a new repository into the catalog.
    pub async fn insert(&self, record: &RepositoryCatalogRecord) -> crate::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO repository_catalog (
                id, org_id, team_id, name, path, remote_url, current_branch, vcs_type,
                last_accessed, state, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&record.id)
        .bind(self.tenant.org_id().as_str())
        .bind(self.team.as_ref().map(|t| t.as_str()))
        .bind(&record.name)
        .bind(&record.path)
        .bind(&record.remote_url)
        .bind(&record.current_branch)
        .bind(&record.vcs_type)
        .bind(record.last_accessed)
        .bind(&record.state)
        .bind(record.created_at)
        .bind(record.updated_at)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Update an existing repository in the catalog.
    pub async fn update(&self, record: &RepositoryCatalogRecord) -> crate::Result<()> {
        sqlx::query(
            r#"
            UPDATE repository_catalog
            SET name = ?, path = ?, remote_url = ?, current_branch = ?,
                vcs_type = ?, last_accessed = ?, state = ?, updated_at = ?
            WHERE id = ? AND org_id = ?
            "#,
        )
        .bind(&record.name)
        .bind(&record.path)
        .bind(&record.remote_url)
        .bind(&record.current_branch)
        .bind(&record.vcs_type)
        .bind(record.last_accessed)
        .bind(&record.state)
        .bind(record.updated_at)
        .bind(&record.id)
        .bind(self.tenant.org_id().as_str())
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Get a repository by ID.
    pub async fn get(&self, id: &str) -> crate::Result<Option<RepositoryCatalogRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, name, path, remote_url, current_branch, vcs_type,
                   last_accessed, state, created_at, updated_at
            FROM repository_catalog
            WHERE id = ? AND org_id = ?
            "#,
        )
        .bind(id)
        .bind(self.tenant.org_id().as_str())
        .fetch_optional(self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(Self::map_row(&row)?)),
            None => Ok(None),
        }
    }

    /// Get a repository by path.
    pub async fn get_by_path(&self, path: &str) -> crate::Result<Option<RepositoryCatalogRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, name, path, remote_url, current_branch, vcs_type,
                   last_accessed, state, created_at, updated_at
            FROM repository_catalog
            WHERE path = ? AND org_id = ?
            "#,
        )
        .bind(path)
        .bind(self.tenant.org_id().as_str())
        .fetch_optional(self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(Self::map_row(&row)?)),
            None => Ok(None),
        }
    }

    /// Get a repository by exact name match.
    ///
    /// Names are matched case-sensitively and must be an exact match.
    /// Only returns repositories belonging to the current tenant.
    pub async fn get_by_name(&self, name: &str) -> crate::Result<Option<RepositoryCatalogRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, name, path, remote_url, current_branch, vcs_type,
                   last_accessed, state, created_at, updated_at
            FROM repository_catalog
            WHERE name = ? AND org_id = ?
            "#,
        )
        .bind(name)
        .bind(self.tenant.org_id().as_str())
        .fetch_optional(self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(Self::map_row(&row)?)),
            None => Ok(None),
        }
    }

    /// List all repositories in the catalog for the current tenant.
    ///
    /// When an active team is set (Org-Team OT4), this narrows to the team's
    /// rows plus org-level (`team_id IS NULL`) rows.
    pub async fn list(&self) -> crate::Result<Vec<RepositoryCatalogRecord>> {
        let mut sql = String::from(
            "SELECT id, name, path, remote_url, current_branch, vcs_type, \
                    last_accessed, state, created_at, updated_at \
             FROM repository_catalog WHERE org_id = ?",
        );
        if self.team.is_some() {
            sql.push_str(" AND (team_id = ? OR team_id IS NULL)");
        }
        sql.push_str(" ORDER BY last_accessed DESC");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(team) = self.team.as_ref() {
            query = query.bind(team.as_str().to_string());
        }
        let rows = query.fetch_all(self.pool).await?;

        rows.iter().map(Self::map_row).collect()
    }

    /// Search repositories by query string (searches name, path, and remote_url).
    pub async fn search(&self, query: &str) -> crate::Result<Vec<RepositoryCatalogRecord>> {
        let pattern = format!("%{}%", query);
        let rows = sqlx::query(
            r#"
            SELECT id, name, path, remote_url, current_branch, vcs_type,
                   last_accessed, state, created_at, updated_at
            FROM repository_catalog
            WHERE org_id = ? AND (name LIKE ? OR path LIKE ? OR remote_url LIKE ?)
            ORDER BY last_accessed DESC
            "#,
        )
        .bind(self.tenant.org_id().as_str())
        .bind(&pattern)
        .bind(&pattern)
        .bind(&pattern)
        .fetch_all(self.pool)
        .await?;

        rows.iter().map(Self::map_row).collect()
    }

    /// Delete a repository from the catalog.
    ///
    /// This will cascade delete all associated metadata entries.
    pub async fn delete(&self, id: &str) -> crate::Result<()> {
        sqlx::query("DELETE FROM repository_catalog WHERE id = ? AND org_id = ?")
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Update the last_accessed timestamp for a repository.
    pub async fn touch(&self, id: &str, timestamp: i64) -> crate::Result<()> {
        sqlx::query(
            "UPDATE repository_catalog SET last_accessed = ?, updated_at = ? WHERE id = ? AND org_id = ?",
        )
        .bind(timestamp)
        .bind(timestamp)
        .bind(id)
        .bind(self.tenant.org_id().as_str())
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Set metadata for a repository.
    pub async fn set_metadata(&self, repo_id: &str, key: &str, value: &str) -> crate::Result<()> {
        // First verify the repository belongs to this tenant
        let exists = sqlx::query("SELECT 1 FROM repository_catalog WHERE id = ? AND org_id = ?")
            .bind(repo_id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(self.pool)
            .await?;

        if exists.is_none() {
            return Err(crate::Error::generic(
                "Repository not found or access denied",
            ));
        }

        let sql = portable(
            self.pool,
            r#"
            INSERT INTO repository_metadata (repo_id, key, value)
            VALUES (?, ?, ?)
            ON CONFLICT(repo_id, key) DO UPDATE SET value = excluded.value
            "#,
        )
        .await?;
        sqlx::query(&sql).bind(repo_id).bind(key).bind(value).execute(self.pool).await?;
        Ok(())
    }

    /// Get metadata value for a repository.
    pub async fn get_metadata(&self, repo_id: &str, key: &str) -> crate::Result<Option<String>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT m.value FROM repository_metadata m
            JOIN repository_catalog r ON m.repo_id = r.id
            WHERE m.repo_id = ? AND m.key = ? AND r.org_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(repo_id)
            .bind(key)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(self.pool)
            .await?;

        match row {
            Some(row) => Ok(Some(row.try_get("value")?)),
            None => Ok(None),
        }
    }

    /// Get all metadata for a repository.
    pub async fn get_all_metadata(
        &self,
        repo_id: &str,
    ) -> crate::Result<std::collections::HashMap<String, String>> {
        let rows = sqlx::query(
            r#"
            SELECT m.key, m.value FROM repository_metadata m
            JOIN repository_catalog r ON m.repo_id = r.id
            WHERE m.repo_id = ? AND r.org_id = ?
            "#,
        )
        .bind(repo_id)
        .bind(self.tenant.org_id().as_str())
        .fetch_all(self.pool)
        .await?;

        let mut metadata = std::collections::HashMap::new();
        for row in rows {
            let key: String = row.try_get("key")?;
            let value: String = row.try_get("value")?;
            metadata.insert(key, value);
        }
        Ok(metadata)
    }

    /// Delete metadata entry for a repository.
    pub async fn delete_metadata(&self, repo_id: &str, key: &str) -> crate::Result<()> {
        sqlx::query(
            r#"
            DELETE FROM repository_metadata
            WHERE repo_id = ? AND key = ?
            AND repo_id IN (SELECT id FROM repository_catalog WHERE org_id = ?)
            "#,
        )
        .bind(repo_id)
        .bind(key)
        .bind(self.tenant.org_id().as_str())
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Delete all metadata for a repository.
    pub async fn delete_all_metadata(&self, repo_id: &str) -> crate::Result<()> {
        sqlx::query(
            r#"
            DELETE FROM repository_metadata
            WHERE repo_id = ?
            AND repo_id IN (SELECT id FROM repository_catalog WHERE org_id = ?)
            "#,
        )
        .bind(repo_id)
        .bind(self.tenant.org_id().as_str())
        .execute(self.pool)
        .await?;
        Ok(())
    }
}

// =============================================================================
// Branch Catalog Types
// =============================================================================

/// Branch lifecycle state.
///
/// Represents the current lifecycle state of a branch within a repository.
/// This mirrors `ah_core::repository::BranchState` for database storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BranchStateDb {
    /// Branch has recent commits and is actively being developed.
    Active,
    /// Branch has been merged into another branch (typically the default branch).
    Merged,
    /// Branch has not received commits in a long time (e.g., 30-90 days).
    Stale,
    /// Branch state cannot be determined.
    #[default]
    Unknown,
}

impl std::fmt::Display for BranchStateDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Active => write!(f, "active"),
            Self::Merged => write!(f, "merged"),
            Self::Stale => write!(f, "stale"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

impl std::str::FromStr for BranchStateDb {
    type Err = crate::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "merged" => Ok(Self::Merged),
            "stale" => Ok(Self::Stale),
            "unknown" => Ok(Self::Unknown),
            _ => Err(crate::Error::generic(format!(
                "Invalid branch state: {}",
                s
            ))),
        }
    }
}

/// Database model for branch catalog entries.
///
/// Represents a branch within a repository with comprehensive metadata.
/// This is the database representation - convert to/from ah_core::BranchInfo
/// for external use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchCatalogRecord {
    /// Unique identifier for the branch record (UUID).
    pub id: String,
    /// Reference to the parent repository (foreign key to repository_catalog.id).
    pub repo_id: String,
    /// Branch name (e.g., "main", "feature/new-ui").
    pub name: String,
    /// Whether this is the default/primary branch.
    pub is_default: bool,
    /// Whether this branch is protected from direct pushes.
    pub is_protected: bool,
    /// SHA or commit identifier for the branch tip.
    pub tip_commit: Option<String>,
    /// Summary message of the tip commit.
    pub tip_commit_message: Option<String>,
    /// Timestamp of the tip commit (Unix epoch seconds).
    pub tip_commit_time: Option<i64>,
    /// Number of commits ahead of upstream.
    pub ahead_count: Option<i64>,
    /// Number of commits behind upstream.
    pub behind_count: Option<i64>,
    /// Whether this is a remote-tracking branch.
    pub is_remote: bool,
    /// Name of the remote (e.g., "origin").
    pub remote: Option<String>,
    /// Full name of the upstream branch (e.g., "origin/main").
    pub upstream: Option<String>,
    /// Branch lifecycle state.
    pub state: BranchStateDb,
    /// Timestamp when this record was created (Unix epoch seconds).
    pub created_at: i64,
    /// Timestamp when this record was last updated (Unix epoch seconds).
    pub updated_at: i64,
}

impl BranchCatalogRecord {
    /// Create a new branch record with sensible defaults.
    pub fn new(id: String, repo_id: String, name: String) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        Self {
            id,
            repo_id,
            name,
            is_default: false,
            is_protected: false,
            tip_commit: None,
            tip_commit_message: None,
            tip_commit_time: None,
            ahead_count: None,
            behind_count: None,
            is_remote: false,
            remote: None,
            upstream: None,
            state: BranchStateDb::Unknown,
            created_at: now,
            updated_at: now,
        }
    }

    /// Check if the branch has unpushed commits.
    pub fn has_unpushed_commits(&self) -> bool {
        self.ahead_count.map(|c| c > 0).unwrap_or(false)
    }

    /// Check if the branch needs to pull from upstream.
    pub fn needs_pull(&self) -> bool {
        self.behind_count.map(|c| c > 0).unwrap_or(false)
    }
}

/// Store for branch catalog operations.
///
/// Provides async CRUD operations for the branch_catalog table using sqlx.
/// All operations are automatically scoped to the tenant from the TenantContext.
pub struct BranchCatalogStore<'a> {
    pool: &'a AnyPool,
    /// Tenant context for future multi-tenant filtering (branches are scoped via repository).
    _tenant: &'a crate::tenant::TenantContext,
}

impl<'a> BranchCatalogStore<'a> {
    /// Create a new BranchCatalogStore with the given database pool and tenant context.
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            _tenant: tenant,
        }
    }

    /// Insert a new branch into the catalog.
    pub async fn insert_branch(&self, record: &BranchCatalogRecord) -> crate::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO branch_catalog (
                id, repo_id, name, is_default, is_protected,
                tip_commit, tip_commit_message, tip_commit_time,
                ahead_count, behind_count, is_remote, remote, upstream,
                state, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&record.id)
        .bind(&record.repo_id)
        .bind(&record.name)
        .bind(record.is_default as i32)
        .bind(record.is_protected as i32)
        .bind(&record.tip_commit)
        .bind(&record.tip_commit_message)
        .bind(record.tip_commit_time)
        .bind(record.ahead_count)
        .bind(record.behind_count)
        .bind(record.is_remote as i32)
        .bind(&record.remote)
        .bind(&record.upstream)
        .bind(record.state.to_string())
        .bind(record.created_at)
        .bind(record.updated_at)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Get a branch by repository ID and name.
    pub async fn get_branch(
        &self,
        repo_id: &str,
        name: &str,
    ) -> crate::Result<Option<BranchCatalogRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, repo_id, name, is_default, is_protected,
                   tip_commit, tip_commit_message, tip_commit_time,
                   ahead_count, behind_count, is_remote, remote, upstream,
                   state, created_at, updated_at
            FROM branch_catalog
            WHERE repo_id = ? AND name = ?
            "#,
        )
        .bind(repo_id)
        .bind(name)
        .fetch_optional(self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(Self::map_row(&row)?)),
            None => Ok(None),
        }
    }

    /// Get a branch by its ID.
    pub async fn get_by_id(&self, id: &str) -> crate::Result<Option<BranchCatalogRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, repo_id, name, is_default, is_protected,
                   tip_commit, tip_commit_message, tip_commit_time,
                   ahead_count, behind_count, is_remote, remote, upstream,
                   state, created_at, updated_at
            FROM branch_catalog
            WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(Self::map_row(&row)?)),
            None => Ok(None),
        }
    }

    /// List all branches for a repository.
    pub async fn list_branches(&self, repo_id: &str) -> crate::Result<Vec<BranchCatalogRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT id, repo_id, name, is_default, is_protected,
                   tip_commit, tip_commit_message, tip_commit_time,
                   ahead_count, behind_count, is_remote, remote, upstream,
                   state, created_at, updated_at
            FROM branch_catalog
            WHERE repo_id = ?
            ORDER BY is_default DESC, name ASC
            "#,
        )
        .bind(repo_id)
        .fetch_all(self.pool)
        .await?;

        let mut branches = Vec::with_capacity(rows.len());
        for row in rows {
            branches.push(Self::map_row(&row)?);
        }
        Ok(branches)
    }

    /// Update an existing branch in the catalog.
    pub async fn update_branch(&self, record: &BranchCatalogRecord) -> crate::Result<()> {
        sqlx::query(
            r#"
            UPDATE branch_catalog
            SET name = ?, is_default = ?, is_protected = ?,
                tip_commit = ?, tip_commit_message = ?, tip_commit_time = ?,
                ahead_count = ?, behind_count = ?, is_remote = ?,
                remote = ?, upstream = ?, state = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&record.name)
        .bind(record.is_default as i32)
        .bind(record.is_protected as i32)
        .bind(&record.tip_commit)
        .bind(&record.tip_commit_message)
        .bind(record.tip_commit_time)
        .bind(record.ahead_count)
        .bind(record.behind_count)
        .bind(record.is_remote as i32)
        .bind(&record.remote)
        .bind(&record.upstream)
        .bind(record.state.to_string())
        .bind(record.updated_at)
        .bind(&record.id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Delete a branch from the catalog.
    pub async fn delete_branch(&self, id: &str) -> crate::Result<()> {
        sqlx::query("DELETE FROM branch_catalog WHERE id = ?")
            .bind(id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Delete a branch by repository ID and name.
    pub async fn delete_branch_by_name(&self, repo_id: &str, name: &str) -> crate::Result<()> {
        sqlx::query("DELETE FROM branch_catalog WHERE repo_id = ? AND name = ?")
            .bind(repo_id)
            .bind(name)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Delete all branches for a repository.
    pub async fn delete_all_branches(&self, repo_id: &str) -> crate::Result<()> {
        sqlx::query("DELETE FROM branch_catalog WHERE repo_id = ?")
            .bind(repo_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Get all merged branches for a repository.
    pub async fn get_merged_branches(
        &self,
        repo_id: &str,
    ) -> crate::Result<Vec<BranchCatalogRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT id, repo_id, name, is_default, is_protected,
                   tip_commit, tip_commit_message, tip_commit_time,
                   ahead_count, behind_count, is_remote, remote, upstream,
                   state, created_at, updated_at
            FROM branch_catalog
            WHERE repo_id = ? AND state = 'merged'
            ORDER BY updated_at DESC
            "#,
        )
        .bind(repo_id)
        .fetch_all(self.pool)
        .await?;

        let mut branches = Vec::with_capacity(rows.len());
        for row in rows {
            branches.push(Self::map_row(&row)?);
        }
        Ok(branches)
    }

    /// Get stale branches for a repository.
    pub async fn get_stale_branches(
        &self,
        repo_id: &str,
        days: u32,
    ) -> crate::Result<Vec<BranchCatalogRecord>> {
        let cutoff = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
            - (days as i64 * 24 * 60 * 60);

        let rows = sqlx::query(
            r#"
            SELECT id, repo_id, name, is_default, is_protected,
                   tip_commit, tip_commit_message, tip_commit_time,
                   ahead_count, behind_count, is_remote, remote, upstream,
                   state, created_at, updated_at
            FROM branch_catalog
            WHERE repo_id = ?
              AND (state = 'stale' OR (tip_commit_time IS NOT NULL AND tip_commit_time < ?))
              AND is_default = 0
            ORDER BY tip_commit_time ASC
            "#,
        )
        .bind(repo_id)
        .bind(cutoff)
        .fetch_all(self.pool)
        .await?;

        let mut branches = Vec::with_capacity(rows.len());
        for row in rows {
            branches.push(Self::map_row(&row)?);
        }
        Ok(branches)
    }

    /// Get the default branch for a repository.
    pub async fn get_default_branch(
        &self,
        repo_id: &str,
    ) -> crate::Result<Option<BranchCatalogRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, repo_id, name, is_default, is_protected,
                   tip_commit, tip_commit_message, tip_commit_time,
                   ahead_count, behind_count, is_remote, remote, upstream,
                   state, created_at, updated_at
            FROM branch_catalog
            WHERE repo_id = ? AND is_default = 1
            LIMIT 1
            "#,
        )
        .bind(repo_id)
        .fetch_optional(self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(Self::map_row(&row)?)),
            None => Ok(None),
        }
    }

    /// Check if a branch exists for a repository.
    pub async fn branch_exists(&self, repo_id: &str, name: &str) -> crate::Result<bool> {
        let row = sqlx::query("SELECT 1 FROM branch_catalog WHERE repo_id = ? AND name = ?")
            .bind(repo_id)
            .bind(name)
            .fetch_optional(self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// Update the state of a branch.
    pub async fn update_state(&self, id: &str, state: BranchStateDb) -> crate::Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        sqlx::query("UPDATE branch_catalog SET state = ?, updated_at = ? WHERE id = ?")
            .bind(state.to_string())
            .bind(now)
            .bind(id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Count branches for a repository.
    pub async fn count_branches(&self, repo_id: &str) -> crate::Result<i64> {
        let row = sqlx::query("SELECT COUNT(*) FROM branch_catalog WHERE repo_id = ?")
            .bind(repo_id)
            .fetch_one(self.pool)
            .await?;
        Ok(row.try_get(0)?)
    }

    /// Map a database row to a BranchCatalogRecord.
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<BranchCatalogRecord> {
        let state_str: String = row.try_get(13)?;
        let state = BranchStateDb::from_str(&state_str).unwrap_or(BranchStateDb::Unknown);

        Ok(BranchCatalogRecord {
            id: row.try_get(0)?,
            repo_id: row.try_get(1)?,
            name: row.try_get(2)?,
            is_default: row.try_get::<i32, _>(3)? != 0,
            is_protected: row.try_get::<i32, _>(4)? != 0,
            tip_commit: row.try_get(5)?,
            tip_commit_message: row.try_get(6)?,
            tip_commit_time: row.try_get(7)?,
            ahead_count: row.try_get(8)?,
            behind_count: row.try_get(9)?,
            is_remote: row.try_get::<i32, _>(10)? != 0,
            remote: row.try_get(11)?,
            upstream: row.try_get(12)?,
            state,
            created_at: row.try_get(14)?,
            updated_at: row.try_get(15)?,
        })
    }
}

// =============================================================================
// Starting Point Types (M7 — Session Starting Points)
// =============================================================================

/// Database record for a session starting point.
///
/// A starting point captures a reproducible workspace state (repository + commit + optional
/// working-copy patch) together with a reference to the backing filesystem snapshot. The
/// database record is a *secondary index* — the snapshot provider owns the actual data. All
/// read paths should verify the backing snapshot still exists and set a tombstone if not
/// (self-healing). The tombstone/purge lifecycle enables graceful cleanup.
///
/// The `storage_json` column stores either a JSON-serialized filesystem
/// `StorageBackend` value or image-artifact ownership metadata. Use
/// [`StartingPointRecord::parse_persisted_backing`] instead of deserializing
/// this field directly so both catalog formats receive the same integrity
/// checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartingPointRecord {
    /// Unique starting point identifier (UUID format).
    pub id: String,
    /// The kind of starting point: "clean-clone", "clean-build", or "dirty".
    pub kind: String,
    /// Repository URL this starting point is associated with.
    pub repo_url: String,
    /// The base commit SHA the starting point was created from.
    pub base_commit: String,
    /// Optional binary patch representing working-copy changes on top of `base_commit`.
    pub working_copy_patch: Option<Vec<u8>>,
    /// JSON-serialized filesystem or image-artifact backing metadata.
    pub storage_json: String,
    /// ISO 8601 timestamp when this starting point was created.
    pub created_at: String,
    /// Approximate disk usage in bytes.
    pub disk_usage_bytes: i64,
    /// Time it took to create this starting point, in milliseconds.
    pub creation_duration_ms: i64,
    /// Record status: "active" or "tombstone".
    pub status: String,
    /// ISO 8601 timestamp when this record was tombstoned (None if active).
    pub tombstoned_at: Option<String>,
    /// ISO 8601 timestamp of the last update.
    pub updated_at: String,
    /// ISO 8601 timestamp of the most recent use, or `None` if never used.
    pub last_used_at: Option<String>,
    /// Number of times this starting point has been used to launch sessions.
    pub use_count: i64,
    /// Full JSON-serialized starting-point artifact metadata.
    pub artifact_json: Option<String>,
    /// Canonical artifact kind, such as "filesystem-snapshot" or "oci-image".
    pub artifact_kind: Option<String>,
    /// Deterministic artifact identity.
    pub artifact_identity: Option<String>,
    /// Optional parent artifact identity.
    pub parent_artifact_identity: Option<String>,
    /// Optional recipe cache key that produced the artifact.
    pub recipe_cache_key: Option<String>,
    /// Resolved source commit materialized in the artifact.
    pub resolved_source_commit: Option<String>,
    /// Source ref requested before commit resolution.
    pub source_ref: Option<String>,
    /// JSON-serialized execution environment selector.
    pub execution_environment_json: Option<String>,
    /// JSON-serialized architecture selector.
    pub architecture_json: Option<String>,
    /// JSON-serialized provider-native artifact reference.
    pub provider_artifact_ref_json: Option<String>,
    /// Artifact size in bytes.
    pub artifact_size_bytes: Option<i64>,
    /// Artifact build or capture duration in milliseconds.
    pub artifact_build_duration_ms: Option<i64>,
    /// ISO 8601 timestamp when the artifact was created.
    pub artifact_created_at: Option<String>,
    /// ISO 8601 timestamp of the most recent artifact use.
    pub artifact_last_used_at: Option<String>,
    /// Number of times the artifact has been used.
    pub artifact_use_count: Option<i64>,
    /// Artifact retention class.
    pub retention_class: Option<String>,
}

/// Validated image-specific ownership fields persisted in `storage_json`.
///
/// These fields identify the provider object while [`StartingPointArtifact`]
/// remains the canonical provider-neutral artifact model. Keeping this as a
/// catalog type, separate from the filesystem-only `StorageBackend`, prevents
/// filesystem providers from treating an image reference as a branchable
/// snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PersistedImageArtifactStorage {
    layer: u8,
    mode: Option<String>,
    artifact_identity: String,
    parent_artifact_identity: Option<String>,
    provider: String,
    reference: String,
}

/// Validated backing metadata for a row in the unified starting-point catalog.
#[derive(Debug, Clone)]
pub enum PersistedStartingPointBacking {
    /// A branchable filesystem snapshot owned by a filesystem provider.
    Filesystem(ah_domain_types::starting_point::StorageBackend),
    /// A reusable container or VM image and its canonical artifact metadata.
    ImageArtifact {
        artifact: Box<ah_domain_types::starting_point::StartingPointArtifact>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum PersistedStartingPointStorageWire {
    FsSnapshot,
    ImageArtifact {
        layer: u8,
        #[serde(default)]
        mode: Option<String>,
        artifact_identity: String,
        #[serde(default)]
        parent_artifact_identity: Option<String>,
        provider: String,
        reference: String,
    },
}

impl StartingPointRecord {
    /// Parse and validate the backing metadata represented by this catalog row.
    ///
    /// Image-backed rows deliberately require both the compact ownership fields
    /// in `storage_json` and the provider-neutral artifact record to agree. A
    /// status or GC reader must fail closed on disagreement instead of omitting
    /// the row from accounting.
    pub fn parse_persisted_backing(&self) -> crate::Result<PersistedStartingPointBacking> {
        let wire: PersistedStartingPointStorageWire = serde_json::from_str(&self.storage_json)
            .map_err(|error| {
                crate::Error::generic(format!(
                    "parse storage for starting point {}: {error}",
                    self.id
                ))
            })?;

        match wire {
            PersistedStartingPointStorageWire::FsSnapshot => {
                let storage = serde_json::from_str(&self.storage_json).map_err(|error| {
                    crate::Error::generic(format!(
                        "parse filesystem storage for starting point {}: {error}",
                        self.id
                    ))
                })?;
                self.parse_filesystem_backing(storage)
            }
            PersistedStartingPointStorageWire::ImageArtifact {
                layer,
                mode,
                artifact_identity,
                parent_artifact_identity,
                provider,
                reference,
            } => self.parse_image_artifact_backing(PersistedImageArtifactStorage {
                layer,
                mode,
                artifact_identity,
                parent_artifact_identity,
                provider,
                reference,
            }),
        }
    }

    fn parse_filesystem_backing(
        &self,
        storage: ah_domain_types::starting_point::StorageBackend,
    ) -> crate::Result<PersistedStartingPointBacking> {
        use ah_domain_types::starting_point::{StartingPointArtifact, StartingPointArtifactKind};

        let has_indexed_artifact_metadata = self.artifact_kind.is_some()
            || self.artifact_identity.is_some()
            || self.parent_artifact_identity.is_some()
            || self.recipe_cache_key.is_some()
            || self.resolved_source_commit.is_some()
            || self.source_ref.is_some()
            || self.execution_environment_json.is_some()
            || self.architecture_json.is_some()
            || self.provider_artifact_ref_json.is_some()
            || self.artifact_size_bytes.is_some()
            || self.artifact_build_duration_ms.is_some()
            || self.artifact_created_at.is_some()
            || self.artifact_last_used_at.is_some()
            || self.artifact_use_count.is_some()
            || self.retention_class.is_some();

        let Some(artifact_json) = self.artifact_json.as_deref() else {
            if has_indexed_artifact_metadata {
                return Err(crate::Error::generic(format!(
                    "starting point {} has incomplete filesystem artifact metadata",
                    self.id
                )));
            }
            return Ok(PersistedStartingPointBacking::Filesystem(storage));
        };

        let artifact: StartingPointArtifact =
            serde_json::from_str(artifact_json).map_err(|error| {
                crate::Error::generic(format!(
                    "parse artifact for filesystem-backed starting point {}: {error}",
                    self.id
                ))
            })?;
        if artifact.kind != StartingPointArtifactKind::FilesystemSnapshot {
            return Err(crate::Error::generic(format!(
                "starting point {} declares filesystem storage with a non-filesystem artifact",
                self.id
            )));
        }
        let expected_identity = artifact.expected_identity();
        if artifact.id != expected_identity {
            return Err(crate::Error::generic(format!(
                "starting point {} has filesystem artifact identity {} that does not match its canonical identity {}",
                self.id, artifact.id, expected_identity
            )));
        }
        if self.artifact_kind.as_deref() != Some(artifact.kind.as_str())
            || self.artifact_identity.as_deref() != Some(artifact.id.as_str())
        {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent filesystem artifact identity or kind",
                self.id
            )));
        }

        let indexed_provider_ref_json = self.provider_artifact_ref_json.as_deref().ok_or_else(|| {
            crate::Error::generic(format!(
                "starting point {} is filesystem-backed but has no indexed provider artifact reference",
                self.id
            ))
        })?;
        let indexed_provider_ref: ah_domain_types::starting_point::ProviderNativeArtifactRef =
            serde_json::from_str(indexed_provider_ref_json).map_err(|error| {
                crate::Error::generic(format!(
                    "parse indexed provider artifact reference for starting point {}: {error}",
                    self.id
                ))
            })?;
        if indexed_provider_ref != artifact.provider_native_artifact_ref {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed provider artifact reference",
                self.id
            )));
        }
        if self.parent_artifact_identity.as_deref()
            != artifact.parent_layer.as_ref().map(|identity| identity.as_str())
        {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed parent artifact identity",
                self.id
            )));
        }

        let ah_domain_types::starting_point::StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            snapshot_meta,
        } = &storage;
        let expected_provider = serde_json::to_value(provider_kind)
            .ok()
            .and_then(|value| value.as_str().map(ToOwned::to_owned))
            .ok_or_else(|| {
                crate::Error::generic(format!(
                    "starting point {} has an unserializable filesystem provider kind",
                    self.id
                ))
            })?;
        let expected_metadata: BTreeMap<String, String> =
            snapshot_meta.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
        if artifact.provider_native_artifact_ref.provider != expected_provider
            || artifact.provider_native_artifact_ref.reference != *snapshot_id
            || artifact.provider_native_artifact_ref.metadata != expected_metadata
        {
            return Err(crate::Error::generic(format!(
                "starting point {} has filesystem storage that disagrees with its artifact reference",
                self.id
            )));
        }

        Ok(PersistedStartingPointBacking::Filesystem(storage))
    }

    fn parse_image_artifact_backing(
        &self,
        storage: PersistedImageArtifactStorage,
    ) -> crate::Result<PersistedStartingPointBacking> {
        for (field, value) in [
            ("artifact_identity", storage.artifact_identity.as_str()),
            ("provider", storage.provider.as_str()),
            ("reference", storage.reference.as_str()),
        ] {
            if is_blank_or_padded(value) {
                return Err(crate::Error::generic(format!(
                    "starting point {} has invalid image-artifact storage: {field} must be non-empty and unpadded",
                    self.id
                )));
            }
        }

        match storage.layer {
            3 => {
                if storage.mode.is_some() {
                    return Err(crate::Error::generic(format!(
                        "starting point {} has invalid Layer-3 image-artifact storage: mode belongs to Layer 4",
                        self.id
                    )));
                }
                if self.kind != "clean-build" {
                    return Err(crate::Error::generic(format!(
                        "starting point {} has invalid Layer-3 image-artifact kind {:?}",
                        self.id, self.kind
                    )));
                }
            }
            4 => {
                if let Some(mode) = storage.mode.as_deref() {
                    let expected_kind = match mode {
                        "clean" => "clean-build",
                        "dirty" => "dirty",
                        other => {
                            return Err(crate::Error::generic(format!(
                                "starting point {} has invalid Layer-4 image-artifact mode {other:?}",
                                self.id
                            )));
                        }
                    };
                    if self.kind != expected_kind {
                        return Err(crate::Error::generic(format!(
                            "starting point {} image-artifact mode {mode:?} conflicts with kind {:?}",
                            self.id, self.kind
                        )));
                    }
                } else if !matches!(self.kind.as_str(), "clean-build" | "dirty") {
                    return Err(crate::Error::generic(format!(
                        "starting point {} has invalid legacy Layer-4 image-artifact kind {:?}",
                        self.id, self.kind
                    )));
                }
            }
            layer => {
                return Err(crate::Error::generic(format!(
                    "starting point {} has unsupported image-artifact layer {layer}",
                    self.id
                )));
            }
        }

        let artifact_json = self.artifact_json.as_deref().ok_or_else(|| {
            crate::Error::generic(format!(
                "starting point {} is image-backed but has no artifact metadata",
                self.id
            ))
        })?;
        let artifact: ah_domain_types::starting_point::StartingPointArtifact =
            serde_json::from_str(artifact_json).map_err(|error| {
                crate::Error::generic(format!(
                    "parse artifact for image-backed starting point {}: {error}",
                    self.id
                ))
            })?;

        if artifact.kind
            == ah_domain_types::starting_point::StartingPointArtifactKind::FilesystemSnapshot
        {
            return Err(crate::Error::generic(format!(
                "starting point {} declares image storage with a filesystem-snapshot artifact",
                self.id
            )));
        }
        let expected_identity = artifact.expected_identity();
        if artifact.id != expected_identity {
            return Err(crate::Error::generic(format!(
                "starting point {} has image artifact identity {} that does not match its canonical identity {}",
                self.id, artifact.id, expected_identity
            )));
        }
        if artifact.id.as_str() != storage.artifact_identity
            || self.artifact_identity.as_deref() != Some(storage.artifact_identity.as_str())
        {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent image artifact identity {:?}",
                self.id, storage.artifact_identity
            )));
        }
        if self.artifact_kind.as_deref() != Some(artifact.kind.as_str()) {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent image artifact kind",
                self.id
            )));
        }
        if artifact.provider_native_artifact_ref.provider != storage.provider
            || artifact.provider_native_artifact_ref.reference != storage.reference
        {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent image provider reference",
                self.id
            )));
        }

        let provider_ref_json = self.provider_artifact_ref_json.as_deref().ok_or_else(|| {
            crate::Error::generic(format!(
                "starting point {} is image-backed but has no indexed provider artifact reference",
                self.id
            ))
        })?;
        let indexed_provider_ref: ah_domain_types::starting_point::ProviderNativeArtifactRef =
            serde_json::from_str(provider_ref_json).map_err(|error| {
                crate::Error::generic(format!(
                    "parse indexed provider artifact reference for starting point {}: {error}",
                    self.id
                ))
            })?;
        if indexed_provider_ref != artifact.provider_native_artifact_ref {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed provider artifact reference",
                self.id
            )));
        }

        if self.recipe_cache_key != artifact.recipe_cache_key {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed recipe cache key",
                self.id
            )));
        }
        if self.resolved_source_commit.as_deref() != Some(artifact.resolved_source_commit.as_str())
        {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed resolved source commit",
                self.id
            )));
        }
        if self.source_ref != artifact.source_ref {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed source ref",
                self.id
            )));
        }

        let execution_environment_json =
            self.execution_environment_json.as_deref().ok_or_else(|| {
                crate::Error::generic(format!(
                    "starting point {} is image-backed but has no indexed execution environment",
                    self.id
                ))
            })?;
        let indexed_execution_environment: ah_domain_types::starting_point::StartingPointExecutionEnvironment =
            serde_json::from_str(execution_environment_json).map_err(|error| {
                crate::Error::generic(format!(
                    "parse indexed execution environment for starting point {}: {error}",
                    self.id
                ))
            })?;
        if indexed_execution_environment != artifact.execution_environment {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed execution environment",
                self.id
            )));
        }

        let architecture_json = self.architecture_json.as_deref().ok_or_else(|| {
            crate::Error::generic(format!(
                "starting point {} is image-backed but has no indexed architecture",
                self.id
            ))
        })?;
        let indexed_architecture: ah_domain_types::starting_point::StartingPointArchitecture =
            serde_json::from_str(architecture_json).map_err(|error| {
                crate::Error::generic(format!(
                    "parse indexed architecture for starting point {}: {error}",
                    self.id
                ))
            })?;
        if indexed_architecture != artifact.architecture {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed architecture",
                self.id
            )));
        }

        let artifact_parent = artifact.parent_layer.as_ref().map(|id| id.as_str());
        if self.parent_artifact_identity.as_deref() != artifact_parent {
            return Err(crate::Error::generic(format!(
                "starting point {} has inconsistent indexed parent artifact identity",
                self.id
            )));
        }
        if let Some(storage_parent) = storage.parent_artifact_identity.as_deref() {
            if is_blank_or_padded(storage_parent) {
                return Err(crate::Error::generic(format!(
                    "starting point {} has invalid image-artifact storage: parent_artifact_identity must be non-empty and unpadded",
                    self.id
                )));
            }
            if artifact_parent != Some(storage_parent) {
                return Err(crate::Error::generic(format!(
                    "starting point {} has inconsistent storage parent artifact identity",
                    self.id
                )));
            }
        }

        Ok(PersistedStartingPointBacking::ImageArtifact {
            artifact: Box::new(artifact),
        })
    }
}

/// Parameters for creating a new starting point record.
#[derive(Debug, Clone)]
pub struct CreateStartingPointParams {
    /// Optional ID (if not provided, a UUID will be generated).
    pub id: Option<String>,
    /// The kind of starting point: "clean-clone", "clean-build", or "dirty".
    pub kind: String,
    /// Repository URL.
    pub repo_url: String,
    /// Base commit SHA.
    pub base_commit: String,
    /// Optional binary working-copy patch.
    pub working_copy_patch: Option<Vec<u8>>,
    /// JSON-serialized filesystem or image-artifact backing metadata.
    pub storage_json: String,
    /// Approximate disk usage in bytes.
    pub disk_usage_bytes: i64,
    /// Creation duration in milliseconds.
    pub creation_duration_ms: i64,
    /// Optional image-backed artifact metadata to persist with the record.
    pub artifact: Option<CreateStartingPointArtifactParams>,
}

/// Parameters for persisting starting-point artifact metadata.
#[derive(Debug, Clone)]
pub struct CreateStartingPointArtifactParams {
    pub artifact_json: String,
    pub artifact_kind: String,
    pub artifact_identity: String,
    pub parent_artifact_identity: Option<String>,
    pub recipe_cache_key: Option<String>,
    pub resolved_source_commit: String,
    pub source_ref: Option<String>,
    pub execution_environment_json: String,
    pub architecture_json: String,
    pub provider_artifact_ref_json: String,
    pub artifact_size_bytes: i64,
    pub artifact_build_duration_ms: i64,
    pub artifact_created_at: String,
    pub artifact_last_used_at: Option<String>,
    pub artifact_use_count: i64,
    pub retention_class: String,
}

/// Parameters for recording a successful Layer-3 project image artifact.
#[derive(Debug, Clone)]
pub struct RecordLayer3ProjectImageArtifactParams {
    /// Repository URL or local repository identifier.
    pub repo_url: String,
    /// Resolved Git commit materialized in the project image, or the commit
    /// from which declared inputs were captured for dependency-only Layer 3.
    pub resolved_source_commit: String,
    /// Source ref requested before resolution, when known.
    pub source_ref: Option<String>,
    /// Recipe cache key that produced the image.
    pub recipe_cache_key: String,
    /// Recipe name from `[recipe].name`.
    pub recipe_name: String,
    /// Verbatim validated recipe TOML used to produce the image.
    ///
    /// AH secret entries contain source names, and host values resolved during
    /// the build are never added to these bytes. Other user-authored literals
    /// are retained verbatim and therefore must not contain secrets.
    pub recipe_toml: String,
    /// Source boundary represented by the Layer-3 image.
    pub source_materialization: ah_domain_types::starting_point::StartingPointSourceMaterialization,
    /// Parent Layer-2/base image reference.
    pub parent_base_image: String,
    /// Parent Layer-2/base digest or alias fallback used in the cache key.
    pub parent_base_image_digest: String,
    /// Provider-neutral artifact kind.
    pub artifact_kind: ah_domain_types::starting_point::StartingPointArtifactKind,
    /// Provider family, such as `oci`, `docker`, `qemu`, `tart`, or `lima`.
    pub provider: String,
    /// Provider-native image reference.
    pub provider_reference: String,
    /// Execution environment selector.
    pub execution_environment: ah_domain_types::starting_point::StartingPointExecutionEnvironment,
    /// Architecture selector.
    pub architecture: ah_domain_types::starting_point::StartingPointArchitecture,
    /// Compatibility size value stored in `artifact_size_bytes`.
    pub size_bytes: u64,
    /// Actual provider storage bytes, when known.
    pub actual_size_bytes: Option<u64>,
    /// Logical provider image size, when known.
    pub logical_size_bytes: Option<u64>,
    /// Wall-clock build duration.
    pub build_duration: std::time::Duration,
    /// Artifact creation time.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Maximum validated recipe source retained in immutable artifact metadata.
///
/// Recipe source is duplicated into both the full artifact JSON and the indexed
/// provider reference. Bounding it prevents a valid but oversized recipe from
/// causing disproportionate local-catalog growth.
pub const MAX_PERSISTED_RECIPE_TOML_BYTES: usize = 1024 * 1024;

fn validate_persisted_recipe_toml_size(recipe_toml: &str) -> crate::Result<()> {
    if recipe_toml.len() > MAX_PERSISTED_RECIPE_TOML_BYTES {
        return Err(crate::Error::generic(format!(
            "validated recipe TOML is {} bytes; immutable artifact provenance is limited to {} bytes",
            recipe_toml.len(),
            MAX_PERSISTED_RECIPE_TOML_BYTES
        )));
    }
    Ok(())
}

/// Parameters for recording a successful Layer-4 branch starting-point image.
#[derive(Debug, Clone)]
pub struct RecordLayer4BranchStartingPointArtifactParams {
    /// Repository URL or local repository identifier.
    pub repo_url: String,
    /// Resolved source commit materialized in the starting-point image.
    pub resolved_source_commit: String,
    /// Source ref requested before resolution, when known.
    pub source_ref: Option<String>,
    /// Recipe/materialization cache key that produced the image.
    pub recipe_cache_key: String,
    /// Recipe name from `[recipe].name`.
    pub recipe_name: String,
    /// Starting-point mode, usually `clean` or `dirty`.
    pub mode: String,
    /// Parent Layer-3 or Layer-4 artifact identity.
    pub parent_artifact_identity: String,
    /// Provider-neutral artifact kind.
    pub artifact_kind: ah_domain_types::starting_point::StartingPointArtifactKind,
    /// Provider family, such as `oci`, `qemu`, `tart`, or `lima`.
    pub provider: String,
    /// Provider-native image reference.
    pub provider_reference: String,
    /// Additional immutable provider-native metadata needed to resolve or
    /// access this artifact. Reserved Layer-4 structural keys are ignored so
    /// callers cannot change the authoritative artifact lineage metadata.
    pub provider_metadata: BTreeMap<String, String>,
    /// Execution environment selector.
    pub execution_environment: ah_domain_types::starting_point::StartingPointExecutionEnvironment,
    /// Architecture selector.
    pub architecture: ah_domain_types::starting_point::StartingPointArchitecture,
    /// Compatibility size value stored in `artifact_size_bytes`.
    pub size_bytes: u64,
    /// Actual provider storage bytes, when known.
    pub actual_size_bytes: Option<u64>,
    /// Logical provider image size, when known.
    pub logical_size_bytes: Option<u64>,
    /// Wall-clock build duration.
    pub build_duration: std::time::Duration,
    /// Artifact creation time.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Filter for querying starting points.
#[derive(Debug, Clone, Default)]
pub struct StartingPointFilter {
    /// Filter by starting point kind.
    pub kind: Option<String>,
    /// Maximum number of results to return.
    pub limit: Option<i64>,
}

/// Canonical identity of the ZFS resources owned by one durable starting point.
///
/// Keeping both members explicit lets allocation, reconciliation, and cleanup
/// agree on the complete ownership closure without interpreting an ad hoc JSON
/// value. The serialized form is stored in both `planned_name` and
/// `resource_identity` so the write-ahead plan and published identity remain
/// byte-for-byte comparable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZfsStartingPointClosureIdentity {
    /// Dataset that backs the starting point.
    pub dataset: String,
    /// Final snapshot under `dataset` used to branch new workspaces.
    pub snapshot: String,
}

impl ZfsStartingPointClosureIdentity {
    /// Construct and validate a complete dataset/snapshot closure.
    pub fn new(dataset: impl Into<String>, snapshot: impl Into<String>) -> crate::Result<Self> {
        let identity = Self {
            dataset: dataset.into(),
            snapshot: snapshot.into(),
        };
        identity.validate()?;
        Ok(identity)
    }

    /// Parse the canonical ledger representation of a closure.
    pub fn from_resource_identity(value: &str) -> crate::Result<Self> {
        let identity: Self = serde_json::from_str(value).map_err(|error| {
            crate::Error::generic(format!(
                "invalid ZFS starting-point closure identity: {error}"
            ))
        })?;
        identity.validate()?;
        if identity.to_resource_identity()? != value {
            return Err(crate::Error::generic(
                "ZFS starting-point closure identity is not canonical",
            ));
        }
        Ok(identity)
    }

    /// Return the canonical ledger representation of this closure.
    pub fn to_resource_identity(&self) -> crate::Result<String> {
        self.validate()?;
        serde_json::to_string(self).map_err(crate::Error::from)
    }

    fn validate(&self) -> crate::Result<()> {
        if is_blank_or_padded(&self.dataset) || is_blank_or_padded(&self.snapshot) {
            return Err(crate::Error::generic(
                "ZFS starting-point closure requires non-empty, unpadded dataset and snapshot names",
            ));
        }
        if self.dataset.contains('@') {
            return Err(crate::Error::generic(
                "ZFS starting-point closure dataset must not contain a snapshot separator",
            ));
        }
        let Some((snapshot_dataset, snapshot_component)) = self.snapshot.split_once('@') else {
            return Err(crate::Error::generic(
                "ZFS starting-point closure snapshot must include its dataset",
            ));
        };
        if snapshot_dataset != self.dataset
            || snapshot_component.is_empty()
            || snapshot_component.contains('@')
        {
            return Err(crate::Error::generic(
                "ZFS starting-point closure snapshot must be a direct snapshot of its dataset",
            ));
        }
        Ok(())
    }
}

/// Exact write-ahead authority required to publish one durable ZFS
/// starting-point closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishZfsStartingPointClosure {
    /// Exact candidate resource-intent row.
    pub intent_id: String,
    /// Exact durable ownership branch.
    pub branch_id: String,
    /// Exact idempotency and ZFS lease token.
    pub idempotency_token: String,
    /// Canonical identity of the complete dataset/snapshot closure.
    pub closure: ZfsStartingPointClosureIdentity,
}

/// Exact authority returned after atomically claiming a published ZFS starting
/// point and transitioning its closure intent to `terminating`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteZfsStartingPointClosureClaim {
    /// Exact metadata tombstone token. It fences restore and finalization.
    pub claim_token: String,
    /// Exact tenant-owned closure intent.
    pub intent_id: String,
    /// Stable ownership root attached to both ZFS members.
    pub branch_id: String,
    /// Stable exact-delete lease token attached to both ZFS members.
    pub idempotency_token: String,
    /// Canonical child-before-parent closure identity.
    pub closure: ZfsStartingPointClosureIdentity,
}

fn is_blank_or_padded(value: &str) -> bool {
    value.is_empty() || value.trim() != value
}

/// Resource kind held while a ZFS starting point is being built but has not
/// yet been atomically published.
pub const ZFS_STARTING_POINT_CANDIDATE_KIND: &str = "starting-point-candidate";

/// Resource kind held after starting-point metadata and substrate ownership
/// have been atomically published.
pub const ZFS_STARTING_POINT_CLOSURE_KIND: &str = "persistent-starting-point-closure";

// =============================================================================
// Starting Point Store
// =============================================================================

/// Database operations for session starting points.
///
/// Provides CRUD operations, tombstone management, and garbage-collection for
/// `StartingPointRecord` entities. All queries are tenant-scoped. Read operations
/// automatically exclude tombstoned records; use `get_including_tombstoned` when the
/// caller needs to inspect a record regardless of its status.
pub struct StartingPointStore {
    pool: AnyPool,
    database: Option<crate::Database>,
    tenant: crate::tenant::TenantContext,
}

impl StartingPointStore {
    /// Create a new StartingPointStore with the given database pool and tenant context.
    ///
    /// All operations will be automatically scoped to the tenant in the context.
    pub fn new(pool: &AnyPool, tenant: &crate::tenant::TenantContext) -> Self {
        Self {
            pool: pool.clone(),
            database: None,
            tenant: tenant.clone(),
        }
    }

    /// Construct a request-scoped store from the typed database org-context
    /// authority. Hosted PostgreSQL request paths must use this constructor;
    /// [`Self::new`] remains available for local SQLite and explicitly
    /// classified background-worker paths.
    pub fn for_database(database: &crate::Database, tenant: &crate::tenant::TenantContext) -> Self {
        Self {
            pool: database.pool().clone(),
            database: Some(database.clone()),
            tenant: tenant.clone(),
        }
    }

    /// Project one active Layer-4 image record into this store's tenant.
    ///
    /// This is the narrow provenance handoff for an isolated execution owner
    /// that must validate a caller-selected image without sharing the caller's
    /// mutable database. The source row is fully validated before insertion,
    /// including recomputing the artifact identity and checking every indexed
    /// selector against the canonical artifact document. Only the image's
    /// immutable launch provenance is copied: working-copy bytes, usage
    /// counters, last-used timestamps, sessions, and all unrelated rows stay in
    /// the source store.
    ///
    /// Repeating the same projection is idempotent. A destination row that
    /// claims the same artifact identity under a different record ID fails
    /// closed, because launch requests name the record ID as well as the
    /// immutable artifact identity.
    pub async fn project_layer4_image_provenance(
        &self,
        source: &StartingPointRecord,
    ) -> crate::Result<StartingPointRecord> {
        if source.status != "active" {
            return Err(crate::Error::generic(format!(
                "cannot project starting point {} because its status is {:?}",
                source.id, source.status
            )));
        }
        if is_blank_or_padded(&source.id) {
            return Err(crate::Error::generic(
                "cannot project a starting point with a blank or padded ID",
            ));
        }

        let PersistedStartingPointBacking::ImageArtifact { artifact } =
            source.parse_persisted_backing()?
        else {
            return Err(crate::Error::generic(format!(
                "cannot project starting point {} because it is not image-backed",
                source.id
            )));
        };
        if source.id != artifact.id.as_str() {
            return Err(crate::Error::generic(format!(
                "cannot project Layer-4 starting point {} because its record ID does not match canonical artifact {}",
                source.id, artifact.id
            )));
        }
        if source.base_commit != artifact.resolved_source_commit {
            return Err(crate::Error::generic(format!(
                "cannot project Layer-4 starting point {} because its base commit does not match canonical artifact provenance",
                source.id
            )));
        }
        let storage: serde_json::Value = serde_json::from_str(&source.storage_json)?;
        if storage.get("layer").and_then(serde_json::Value::as_u64) != Some(4) {
            return Err(crate::Error::generic(format!(
                "cannot project starting point {} because it is not a Layer-4 image",
                source.id
            )));
        }

        let mode = match source.kind.as_str() {
            "clean-build" => "clean",
            "dirty" => "dirty",
            other => {
                return Err(crate::Error::generic(format!(
                    "cannot project Layer-4 starting point {} with kind {other:?}",
                    source.id
                )));
            }
        };

        let mut artifact = *artifact;
        artifact.last_used_at = None;
        artifact.use_count = 0;
        let artifact_identity = artifact.id.as_str().to_string();
        let parent_artifact_identity =
            artifact.parent_layer.as_ref().map(|identity| identity.as_str().to_string());
        let storage_json = serde_json::json!({
            "type": "image-artifact",
            "layer": 4,
            "mode": mode,
            "artifact_identity": artifact_identity,
            "parent_artifact_identity": parent_artifact_identity,
            "provider": artifact.provider_native_artifact_ref.provider.clone(),
            "reference": artifact.provider_native_artifact_ref.reference.clone(),
        })
        .to_string();
        let artifact_params = CreateStartingPointArtifactParams {
            artifact_json: serde_json::to_string(&artifact)?,
            artifact_kind: artifact.kind.as_str().to_string(),
            artifact_identity: artifact.id.as_str().to_string(),
            parent_artifact_identity: artifact
                .parent_layer
                .as_ref()
                .map(|identity| identity.as_str().to_string()),
            recipe_cache_key: artifact.recipe_cache_key.clone(),
            resolved_source_commit: artifact.resolved_source_commit.clone(),
            source_ref: artifact.source_ref.clone(),
            execution_environment_json: serde_json::to_string(&artifact.execution_environment)?,
            architecture_json: serde_json::to_string(&artifact.architecture)?,
            provider_artifact_ref_json: serde_json::to_string(
                &artifact.provider_native_artifact_ref,
            )?,
            artifact_size_bytes: i64::try_from(artifact.size_bytes).unwrap_or(i64::MAX),
            artifact_build_duration_ms: i64::try_from(artifact.build_duration.as_millis())
                .unwrap_or(i64::MAX),
            artifact_created_at: artifact.created_at.to_rfc3339(),
            artifact_last_used_at: None,
            artifact_use_count: 0,
            retention_class: artifact.retention_class.as_str().to_string(),
        };
        let projected = self
            .insert_or_get_existing_artifact(
                &CreateStartingPointParams {
                    id: Some(source.id.clone()),
                    kind: source.kind.clone(),
                    repo_url: source.repo_url.clone(),
                    base_commit: source.base_commit.clone(),
                    working_copy_patch: None,
                    storage_json,
                    disk_usage_bytes: i64::try_from(artifact.size_bytes).unwrap_or(i64::MAX),
                    creation_duration_ms: i64::try_from(artifact.build_duration.as_millis())
                        .unwrap_or(i64::MAX),
                    artifact: Some(artifact_params),
                },
                artifact.id.as_str(),
            )
            .await?;
        if projected.id != source.id {
            return Err(crate::Error::generic(format!(
                "cannot project starting point {} because destination artifact {} is already bound to record {}",
                source.id, artifact.id, projected.id
            )));
        }
        projected.parse_persisted_backing()?;
        Ok(projected)
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'_, Any>> {
        if let Some(database) = &self.database {
            database.begin_tenant_tx(self.tenant.org_id().as_str()).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    /// Return a resource-intent store over this exact durable pool.
    ///
    /// Higher-level starting-point orchestration must use this accessor instead
    /// of reopening the daemon database. Sharing the configured pool preserves
    /// SQLite busy/WAL behavior and keeps one logical lifecycle on one database
    /// ownership boundary.
    pub fn resource_intent_store(&self) -> crate::ResourceIntentStore {
        crate::ResourceIntentStore::new(&self.pool)
    }

    /// Record a successful Layer-3 project image build in the unified
    /// starting-point artifact store.
    ///
    /// The row is idempotent by deterministic artifact identity: repeated calls
    /// for the same immutable selectors return the existing record.
    pub async fn record_layer3_project_image_artifact(
        &self,
        params: &RecordLayer3ProjectImageArtifactParams,
    ) -> crate::Result<StartingPointRecord> {
        use ah_domain_types::starting_point::{
            ProviderNativeArtifactRef, StartingPointArtifact, StartingPointArtifactIdentityInput,
            StartingPointArtifactInit, StartingPointRetentionClass,
            StartingPointSourceMaterialization,
        };

        validate_persisted_recipe_toml_size(&params.recipe_toml)?;
        if params.source_materialization == StartingPointSourceMaterialization::DependencyInputsOnly
        {
            let valid_cache_key = params.recipe_cache_key.len() == 64
                && params.recipe_cache_key.bytes().all(|byte| byte.is_ascii_hexdigit())
                && params.recipe_cache_key.bytes().all(|byte| !byte.is_ascii_uppercase());
            let valid_commit = matches!(params.resolved_source_commit.len(), 40 | 64)
                && params
                    .resolved_source_commit
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
            if !valid_cache_key || !valid_commit {
                return Err(crate::Error::generic(
                    "dependency-only Layer-3 artifacts require a lowercase SHA-256 cache key and a resolved SHA-1 or SHA-256 Git OID",
                ));
            }
            if !params
                .provider_reference
                .ends_with(&format!("layer3-{}", params.recipe_cache_key))
            {
                return Err(crate::Error::generic(
                    "dependency-only Layer-3 provider reference is not content-addressed by the complete cache key",
                ));
            }
        }

        let mut parent_metadata = BTreeMap::new();
        parent_metadata.insert(
            "digest".to_string(),
            params.parent_base_image_digest.clone(),
        );
        parent_metadata.insert("layer".to_string(), "2".to_string());
        let parent_ref = ProviderNativeArtifactRef {
            provider: params.provider.clone(),
            reference: params.parent_base_image.clone(),
            metadata: parent_metadata,
        };
        let parent_layer =
            StartingPointArtifact::compute_identity(StartingPointArtifactIdentityInput {
                kind: params.artifact_kind,
                parent_layer: None,
                recipe_cache_key: None,
                source_materialization: StartingPointSourceMaterialization::FullCheckout,
                resolved_source_commit: &params.parent_base_image_digest,
                source_ref: None,
                execution_environment: &params.execution_environment,
                architecture: &params.architecture,
                provider_native_artifact_ref: &parent_ref,
            });

        let mut provider_metadata = BTreeMap::new();
        provider_metadata.insert("layer".to_string(), "3".to_string());
        provider_metadata.insert("recipe_name".to_string(), params.recipe_name.clone());
        provider_metadata.insert("recipe_toml".to_string(), params.recipe_toml.clone());
        provider_metadata.insert(
            "parent_base_image".to_string(),
            params.parent_base_image.clone(),
        );
        provider_metadata.insert(
            "parent_base_image_digest".to_string(),
            params.parent_base_image_digest.clone(),
        );
        if params.source_materialization == StartingPointSourceMaterialization::DependencyInputsOnly
        {
            provider_metadata.insert(
                "source_materialization".to_string(),
                "dependency-inputs-only".to_string(),
            );
            provider_metadata.insert(
                "dependency_cache_key".to_string(),
                params.recipe_cache_key.clone(),
            );
            provider_metadata.insert(
                "immutable_reference".to_string(),
                "content-addressed-v1".to_string(),
            );
        }
        let provider_native_artifact_ref = ProviderNativeArtifactRef {
            provider: params.provider.clone(),
            reference: params.provider_reference.clone(),
            metadata: provider_metadata,
        };
        let artifact = StartingPointArtifact::new(StartingPointArtifactInit {
            kind: params.artifact_kind,
            parent_layer: Some(parent_layer),
            recipe_cache_key: Some(params.recipe_cache_key.clone()),
            source_materialization: params.source_materialization,
            resolved_source_commit: params.resolved_source_commit.clone(),
            source_ref: params.source_ref.clone(),
            execution_environment: params.execution_environment.clone(),
            architecture: params.architecture.clone(),
            provider_native_artifact_ref,
            size_bytes: params.size_bytes,
            actual_size_bytes: params.actual_size_bytes,
            logical_size_bytes: params.logical_size_bytes,
            cloud_storage_cost: None,
            build_duration: params.build_duration,
            created_at: params.created_at,
            last_used_at: None,
            use_count: 0,
            retention_class: StartingPointRetentionClass::Cache,
        });

        let artifact_params = CreateStartingPointArtifactParams {
            artifact_json: serde_json::to_string(&artifact)?,
            artifact_kind: artifact.kind.as_str().to_string(),
            artifact_identity: artifact.id.as_str().to_string(),
            parent_artifact_identity: artifact
                .parent_layer
                .as_ref()
                .map(|id| id.as_str().to_string()),
            recipe_cache_key: artifact.recipe_cache_key.clone(),
            resolved_source_commit: artifact.resolved_source_commit.clone(),
            source_ref: artifact.source_ref.clone(),
            execution_environment_json: serde_json::to_string(&artifact.execution_environment)?,
            architecture_json: serde_json::to_string(&artifact.architecture)?,
            provider_artifact_ref_json: serde_json::to_string(
                &artifact.provider_native_artifact_ref,
            )?,
            artifact_size_bytes: i64::try_from(artifact.size_bytes).unwrap_or(i64::MAX),
            artifact_build_duration_ms: i64::try_from(artifact.build_duration.as_millis())
                .unwrap_or(i64::MAX),
            artifact_created_at: artifact.created_at.to_rfc3339(),
            artifact_last_used_at: artifact.last_used_at.map(|used_at| used_at.to_rfc3339()),
            artifact_use_count: i64::try_from(artifact.use_count).unwrap_or(i64::MAX),
            retention_class: artifact.retention_class.as_str().to_string(),
        };
        let storage_json = serde_json::json!({
            "type": "image-artifact",
            "layer": 3,
            "artifact_identity": artifact.id.as_str(),
            "provider": params.provider.clone(),
            "reference": params.provider_reference.clone(),
        })
        .to_string();
        self.insert_or_get_existing_artifact(
            &CreateStartingPointParams {
                id: Some(artifact.id.as_str().to_string()),
                kind: "clean-build".to_string(),
                repo_url: params.repo_url.clone(),
                base_commit: params.resolved_source_commit.clone(),
                working_copy_patch: None,
                storage_json,
                disk_usage_bytes: i64::try_from(params.size_bytes).unwrap_or(i64::MAX),
                creation_duration_ms: i64::try_from(params.build_duration.as_millis())
                    .unwrap_or(i64::MAX),
                artifact: Some(artifact_params),
            },
            artifact.id.as_str(),
        )
        .await
    }

    /// Record a successful Layer-4 branch starting-point image build in the
    /// unified starting-point artifact store.
    ///
    /// The row is inserted only after the provider image has been finalized by
    /// the caller. The insert is idempotent by deterministic artifact identity:
    /// repeated calls for the same immutable selectors return the existing row.
    pub async fn record_layer4_branch_starting_point_artifact(
        &self,
        params: &RecordLayer4BranchStartingPointArtifactParams,
    ) -> crate::Result<StartingPointRecord> {
        use ah_domain_types::starting_point::{
            ProviderNativeArtifactRef, StartingPointArtifact, StartingPointArtifactId,
            StartingPointArtifactInit, StartingPointRetentionClass,
        };

        if let Some(recipe_toml) = params.provider_metadata.get("recipe_toml") {
            validate_persisted_recipe_toml_size(recipe_toml)?;
        }

        let parent_layer = StartingPointArtifactId::new(params.parent_artifact_identity.clone());
        let mut provider_metadata = BTreeMap::new();
        provider_metadata.insert("layer".to_string(), "4".to_string());
        provider_metadata.insert("recipe_name".to_string(), params.recipe_name.clone());
        provider_metadata.insert("mode".to_string(), params.mode.clone());
        provider_metadata.insert(
            "parent_artifact_identity".to_string(),
            params.parent_artifact_identity.clone(),
        );
        provider_metadata.extend(
            params
                .provider_metadata
                .iter()
                .filter(|(key, _)| !layer4_provider_metadata_reserved_key(key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        let provider_native_artifact_ref = ProviderNativeArtifactRef {
            provider: params.provider.clone(),
            reference: params.provider_reference.clone(),
            metadata: provider_metadata,
        };
        let artifact = StartingPointArtifact::new(StartingPointArtifactInit {
            kind: params.artifact_kind,
            parent_layer: Some(parent_layer),
            recipe_cache_key: Some(params.recipe_cache_key.clone()),
            source_materialization:
                ah_domain_types::starting_point::StartingPointSourceMaterialization::FullCheckout,
            resolved_source_commit: params.resolved_source_commit.clone(),
            source_ref: params.source_ref.clone(),
            execution_environment: params.execution_environment.clone(),
            architecture: params.architecture.clone(),
            provider_native_artifact_ref,
            size_bytes: params.size_bytes,
            actual_size_bytes: params.actual_size_bytes,
            logical_size_bytes: params.logical_size_bytes,
            cloud_storage_cost: None,
            build_duration: params.build_duration,
            created_at: params.created_at,
            last_used_at: None,
            use_count: 0,
            retention_class: StartingPointRetentionClass::Cache,
        });

        let artifact_params = CreateStartingPointArtifactParams {
            artifact_json: serde_json::to_string(&artifact)?,
            artifact_kind: artifact.kind.as_str().to_string(),
            artifact_identity: artifact.id.as_str().to_string(),
            parent_artifact_identity: artifact
                .parent_layer
                .as_ref()
                .map(|id| id.as_str().to_string()),
            recipe_cache_key: artifact.recipe_cache_key.clone(),
            resolved_source_commit: artifact.resolved_source_commit.clone(),
            source_ref: artifact.source_ref.clone(),
            execution_environment_json: serde_json::to_string(&artifact.execution_environment)?,
            architecture_json: serde_json::to_string(&artifact.architecture)?,
            provider_artifact_ref_json: serde_json::to_string(
                &artifact.provider_native_artifact_ref,
            )?,
            artifact_size_bytes: i64::try_from(artifact.size_bytes).unwrap_or(i64::MAX),
            artifact_build_duration_ms: i64::try_from(artifact.build_duration.as_millis())
                .unwrap_or(i64::MAX),
            artifact_created_at: artifact.created_at.to_rfc3339(),
            artifact_last_used_at: artifact.last_used_at.map(|used_at| used_at.to_rfc3339()),
            artifact_use_count: i64::try_from(artifact.use_count).unwrap_or(i64::MAX),
            retention_class: artifact.retention_class.as_str().to_string(),
        };
        let storage_json = serde_json::json!({
            "type": "image-artifact",
            "layer": 4,
            "mode": params.mode,
            "artifact_identity": artifact.id.as_str(),
            "parent_artifact_identity": params.parent_artifact_identity,
            "provider": params.provider,
            "reference": params.provider_reference,
        })
        .to_string();
        let kind = if params.mode == "dirty" {
            "dirty"
        } else {
            "clean-build"
        };

        self.insert_or_get_existing_artifact(
            &CreateStartingPointParams {
                id: Some(artifact.id.as_str().to_string()),
                kind: kind.to_string(),
                repo_url: params.repo_url.clone(),
                base_commit: params.resolved_source_commit.clone(),
                working_copy_patch: None,
                storage_json,
                disk_usage_bytes: i64::try_from(params.size_bytes).unwrap_or(i64::MAX),
                creation_duration_ms: i64::try_from(params.build_duration.as_millis())
                    .unwrap_or(i64::MAX),
                artifact: Some(artifact_params),
            },
            artifact.id.as_str(),
        )
        .await
    }

    async fn get_by_artifact_identity_including_tombstoned_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        artifact_identity: &str,
    ) -> crate::Result<Option<StartingPointRecord>> {
        let sql = portable_conn(
            conn,
            r#"
            SELECT id, kind, repo_url, base_commit, working_copy_patch, storage_json,
                   created_at, disk_usage_bytes, creation_duration_ms,
                   status, tombstoned_at, updated_at, last_used_at, use_count,
                   artifact_json, artifact_kind, artifact_identity,
                   parent_artifact_identity, recipe_cache_key, resolved_source_commit,
                   source_ref, execution_environment_json, architecture_json,
                   provider_artifact_ref_json, artifact_size_bytes,
                   artifact_build_duration_ms, artifact_created_at,
                   artifact_last_used_at, artifact_use_count, retention_class
            FROM starting_points
            WHERE artifact_identity = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(artifact_identity)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(conn)
            .await?;

        row.map(|row| Self::map_row(&row)).transpose()
    }

    async fn insert_or_get_existing_artifact(
        &self,
        params: &CreateStartingPointParams,
        artifact_identity: &str,
    ) -> crate::Result<StartingPointRecord> {
        let mut tx = self.begin_operation().await?;
        if let Some(existing) = self
            .get_by_artifact_identity_including_tombstoned_on(tx.as_mut(), artifact_identity)
            .await?
        {
            tx.commit().await?;
            return Ok(existing);
        }

        let id = params.id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.insert_on(tx.as_mut(), params, &id, true, None).await?;
        let record = self
            .get_by_artifact_identity_including_tombstoned_on(tx.as_mut(), artifact_identity)
            .await?
            .ok_or_else(|| {
                crate::Error::generic(
                    "Failed to retrieve idempotently created starting-point artifact",
                )
            })?;
        tx.commit().await?;
        Ok(record)
    }

    /// Insert a new starting point record and return it.
    ///
    /// The record is automatically assigned to the tenant from the TenantContext and
    /// created with `status = 'active'`.
    pub async fn insert(
        &self,
        params: &CreateStartingPointParams,
    ) -> crate::Result<StartingPointRecord> {
        self.insert_with_optional_created_at(params, None).await
    }

    /// Insert a starting point while preserving its authoritative creation time.
    ///
    /// Snapshot providers use this when publication and metadata persistence are
    /// separate operations. Ordinary callers should use [`Self::insert`], which
    /// assigns database time at insertion.
    pub async fn insert_with_created_at(
        &self,
        params: &CreateStartingPointParams,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> crate::Result<StartingPointRecord> {
        let created_at = created_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        self.insert_with_optional_created_at(params, Some(created_at.as_str())).await
    }

    async fn insert_with_optional_created_at(
        &self,
        params: &CreateStartingPointParams,
        created_at: Option<&str>,
    ) -> crate::Result<StartingPointRecord> {
        let id = params.id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let mut tx = self.begin_operation().await?;
        self.insert_on(tx.as_mut(), params, &id, false, created_at).await?;
        let record = self
            .get_on(tx.as_mut(), &id, false)
            .await?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve created starting point"))?;
        tx.commit().await?;
        Ok(record)
    }

    /// Commit an organization-scoped ZFS starting-point candidate before any
    /// substrate allocation.
    ///
    /// This is the write-ahead half of [`Self::publish_zfs_closure`]. It leaves
    /// ordinary [`crate::ResourceIntentStore`] callers unchanged while ensuring
    /// that only this store's tenant can later publish the candidate. Reusing a
    /// token is idempotent only when every exact plan field and the tenant match.
    pub async fn commit_zfs_candidate(
        &self,
        plan: &crate::ResourceIntentPlan,
    ) -> crate::Result<crate::ResourceIntent> {
        if plan.provider != crate::ResourceProvider::Zfs
            || plan.resource_kind != ZFS_STARTING_POINT_CANDIDATE_KIND
        {
            return Err(crate::Error::generic(format!(
                "ZFS starting-point candidate requires provider 'zfs' and resource kind '{ZFS_STARTING_POINT_CANDIDATE_KIND}'"
            )));
        }
        if is_blank_or_padded(&plan.branch_id)
            || is_blank_or_padded(&plan.planned_name)
            || is_blank_or_padded(&plan.idempotency_token)
        {
            return Err(crate::Error::generic(
                "ZFS starting-point candidate requires a complete exact plan",
            ));
        }
        ZfsStartingPointClosureIdentity::from_resource_identity(&plan.planned_name)?;

        let mut tx = self.begin_operation().await?;
        // Make branch validation the transaction's first write. SQLite WAL
        // transactions start deferred, and a read followed by a concurrent
        // commit cannot be promoted to a writer (SQLITE_BUSY_SNAPSHOT):
        // https://www.sqlite.org/isolation.html#isolation_and_concurrency
        // This no-op update both validates the durable ownership root and
        // acquires writer authority before any candidate state is read.
        let branch_sql = portable_conn(
            tx.as_mut(),
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = ?",
        );
        if sqlx::query(&branch_sql)
            .bind(&plan.branch_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Err(crate::Error::generic(format!(
                "cannot commit ZFS starting-point candidate: owning branch '{}' does not exist (branch must be committed before its first resource intent)",
                plan.branch_id
            )));
        }

        let now = crate::db_time::db_now_conn(&mut tx).await?;
        let intent_id = uuid::Uuid::new_v4().to_string();
        let owner_org_expression = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let insert_template = format!(
            r#"
            INSERT INTO resource_intents (
                id, branch_id, provider, resource_kind, planned_name,
                idempotency_token, state, resource_identity, created_at,
                last_seen, owner_org_id
            )
            VALUES (?, ?, 'zfs', ?, ?, ?, 'creating', NULL, ?, ?, {owner_org_expression})
            ON CONFLICT (idempotency_token) DO NOTHING
            "#,
        );
        let insert_sql = portable_conn(tx.as_mut(), &insert_template);
        sqlx::query(&insert_sql)
            .bind(&intent_id)
            .bind(&plan.branch_id)
            .bind(ZFS_STARTING_POINT_CANDIDATE_KIND)
            .bind(&plan.planned_name)
            .bind(&plan.idempotency_token)
            .bind(&now)
            .bind(&now)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;

        let owner_org_predicate = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "owner_org_id = CAST(? AS UUID)"
        } else {
            "owner_org_id = ?"
        };
        let exact_template = format!(
            r#"
            SELECT id, created_at, last_seen
            FROM resource_intents
            WHERE {owner_org_predicate}
              AND branch_id = ?
              AND provider = 'zfs'
              AND resource_kind = ?
              AND planned_name = ?
              AND idempotency_token = ?
              AND state = 'creating'
              AND resource_identity IS NULL
            LIMIT 1
            "#,
        );
        let exact_sql = portable_conn(tx.as_mut(), &exact_template);
        let exact = sqlx::query(&exact_sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&plan.branch_id)
            .bind(ZFS_STARTING_POINT_CANDIDATE_KIND)
            .bind(&plan.planned_name)
            .bind(&plan.idempotency_token)
            .fetch_optional(tx.as_mut())
            .await?;
        let Some(exact) = exact else {
            tx.rollback().await?;
            return Err(crate::Error::generic(format!(
                "ZFS starting-point candidate token '{}' is already bound to a foreign, mismatched, or non-creating intent",
                plan.idempotency_token
            )));
        };
        let intent_id = exact.try_get::<String, _>("id")?;
        let intent = crate::ResourceIntent {
            id: intent_id,
            branch_id: plan.branch_id.clone(),
            provider: crate::ResourceProvider::Zfs,
            resource_kind: ZFS_STARTING_POINT_CANDIDATE_KIND.to_string(),
            planned_name: plan.planned_name.clone(),
            idempotency_token: plan.idempotency_token.clone(),
            state: crate::ResourceIntentState::Creating,
            resource_identity: None,
            created_at: exact.try_get("created_at")?,
            last_seen: exact.try_get("last_seen")?,
        };
        tx.commit().await?;
        Ok(intent)
    }

    /// Atomically publish a starting point and promote its write-ahead ZFS
    /// candidate intent to durable closure ownership.
    ///
    /// The candidate must belong to this store's organization and match the
    /// exact intent id, branch, token, kind, state, and planned closure
    /// identity. A missing, foreign, already-running, terminating, or otherwise
    /// mismatched intent rejects publication. The metadata insert and intent
    /// promotion commit together, so neither can become visible alone.
    pub async fn publish_zfs_closure(
        &self,
        params: &CreateStartingPointParams,
        created_at: chrono::DateTime<chrono::Utc>,
        candidate: &PublishZfsStartingPointClosure,
    ) -> crate::Result<StartingPointRecord> {
        let id = params.id.as_deref().ok_or_else(|| {
            crate::Error::generic(
                "durable ZFS starting-point publication requires an explicit metadata id",
            )
        })?;
        if is_blank_or_padded(id)
            || is_blank_or_padded(&candidate.intent_id)
            || is_blank_or_padded(&candidate.branch_id)
            || is_blank_or_padded(&candidate.idempotency_token)
        {
            return Err(crate::Error::generic(
                "durable ZFS starting-point publication requires complete candidate authority",
            ));
        }
        uuid::Uuid::parse_str(&candidate.intent_id).map_err(|error| {
            crate::Error::generic(format!(
                "durable ZFS starting-point publication requires a valid candidate intent id: {error}"
            ))
        })?;
        let closure_identity = candidate.closure.to_resource_identity()?;
        let storage: ah_domain_types::starting_point::StorageBackend = serde_json::from_str(
            &params.storage_json,
        )
        .map_err(|error| {
            crate::Error::generic(format!(
                "durable ZFS starting-point publication requires valid storage metadata: {error}"
            ))
        })?;
        let ah_domain_types::starting_point::StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            ..
        } = storage;
        if provider_kind != ah_domain_types::fs_snapshots::SnapshotProviderKind::Zfs
            || snapshot_id != candidate.closure.snapshot
        {
            return Err(crate::Error::generic(
                "durable ZFS starting-point metadata must reference the exact candidate snapshot",
            ));
        }

        let mut tx = self.begin_operation().await?;
        let owner_org_predicate = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "owner_org_id = CAST(? AS UUID)"
        } else {
            "owner_org_id = ?"
        };
        // Lock the exact tenant-owned candidate as the first statement in the
        // transaction. Besides fencing concurrent publication, making this a
        // write prevents SQLite from taking a stale read snapshot that cannot
        // later be promoted for the metadata insert and candidate transition.
        let candidate_template = format!(
            r#"
            UPDATE resource_intents
            SET last_seen = last_seen
            WHERE id = ?
              AND {owner_org_predicate}
              AND branch_id = ?
              AND provider = 'zfs'
              AND resource_kind = ?
              AND planned_name = ?
              AND idempotency_token = ?
              AND state = 'creating'
              AND resource_identity IS NULL
            "#,
        );
        let candidate_sql = portable_conn(tx.as_mut(), &candidate_template);
        let candidate_exists = sqlx::query(&candidate_sql)
            .bind(&candidate.intent_id)
            .bind(self.tenant.org_id().as_str())
            .bind(&candidate.branch_id)
            .bind(ZFS_STARTING_POINT_CANDIDATE_KIND)
            .bind(&closure_identity)
            .bind(&candidate.idempotency_token)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            == 1;
        if !candidate_exists {
            tx.rollback().await?;
            return Err(crate::Error::generic(format!(
                "ZFS starting-point candidate '{}' is absent, foreign, mismatched, or no longer creating",
                candidate.intent_id
            )));
        }

        let created_at = created_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        self.insert_on(tx.as_mut(), params, id, false, Some(&created_at)).await?;

        let now = crate::db_time::db_now_conn(&mut tx).await?;
        let promote_template = format!(
            r#"
            UPDATE resource_intents
            SET resource_kind = ?, resource_identity = ?, state = 'running', last_seen = ?
            WHERE id = ?
              AND {owner_org_predicate}
              AND branch_id = ?
              AND provider = 'zfs'
              AND resource_kind = ?
              AND planned_name = ?
              AND idempotency_token = ?
              AND state = 'creating'
              AND resource_identity IS NULL
            "#,
        );
        let promote_sql = portable_conn(tx.as_mut(), &promote_template);
        let promoted = sqlx::query(&promote_sql)
            .bind(ZFS_STARTING_POINT_CLOSURE_KIND)
            .bind(&closure_identity)
            .bind(&now)
            .bind(&candidate.intent_id)
            .bind(self.tenant.org_id().as_str())
            .bind(&candidate.branch_id)
            .bind(ZFS_STARTING_POINT_CANDIDATE_KIND)
            .bind(&closure_identity)
            .bind(&candidate.idempotency_token)
            .execute(tx.as_mut())
            .await?;
        if promoted.rows_affected() != 1 {
            tx.rollback().await?;
            return Err(crate::Error::generic(format!(
                "ZFS starting-point candidate '{}' changed before atomic publication",
                candidate.intent_id
            )));
        }

        let record = self.get_on(tx.as_mut(), id, false).await?.ok_or_else(|| {
            crate::Error::generic("starting-point metadata vanished during atomic ZFS publication")
        })?;
        tx.commit().await?;
        Ok(record)
    }

    /// Atomically claim a published ZFS starting point and authorize teardown
    /// of its exact closure.
    ///
    /// The metadata tombstone and the intent's `terminating` transition commit
    /// together. A session that references the starting point fences the claim,
    /// as does a foreign tenant, mismatched closure, or non-published intent.
    /// Retrying after a restored metadata claim is allowed while the exact
    /// intent remains `terminating`, or after a concurrent reconciler has
    /// confirmed the substrate absent and moved it to `terminated`. Terminal
    /// intent authority is never revived.
    pub async fn claim_zfs_closure_for_delete(
        &self,
        id: &str,
        closure: &ZfsStartingPointClosureIdentity,
    ) -> crate::Result<Option<DeleteZfsStartingPointClosureClaim>> {
        if is_blank_or_padded(id) {
            return Err(crate::Error::generic(
                "ZFS starting-point deletion requires a non-empty metadata id",
            ));
        }
        let closure_identity = closure.to_resource_identity()?;
        let mut tx = self.begin_operation().await?;
        // Lock the active tenant-owned metadata row before reading any closure
        // authority. SQLite WAL transactions start deferred, and a read
        // followed by a concurrent commit cannot be promoted to a writer
        // (SQLITE_BUSY_SNAPSHOT):
        // https://www.sqlite.org/isolation.html#isolation_and_concurrency
        // This no-op update waits through ordinary writer contention before a
        // read snapshot exists. PostgreSQL gains the equivalent row lock.
        let lock_sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE starting_points
            SET status = status
            WHERE id = ? AND CAST(org_id AS TEXT) = ? AND status = 'active'
            "#,
        );
        if sqlx::query(&lock_sql)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Ok(None);
        }

        let metadata_sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT storage_json
            FROM starting_points
            WHERE id = ? AND CAST(org_id AS TEXT) = ? AND status = 'active'
            LIMIT 1
            "#,
        );
        let Some(metadata) = sqlx::query(&metadata_sql)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(tx.as_mut())
            .await?
        else {
            tx.rollback().await?;
            return Ok(None);
        };
        let storage_json = metadata.try_get::<String, _>("storage_json")?;
        let storage: ah_domain_types::starting_point::StorageBackend =
            serde_json::from_str(&storage_json).map_err(|error| {
                crate::Error::generic(format!(
                    "published ZFS starting point has invalid storage metadata: {error}"
                ))
            })?;
        let ah_domain_types::starting_point::StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            ..
        } = storage;
        if provider_kind != ah_domain_types::fs_snapshots::SnapshotProviderKind::Zfs
            || snapshot_id != closure.snapshot
        {
            tx.rollback().await?;
            return Err(crate::Error::generic(
                "published ZFS starting-point metadata does not match the requested closure",
            ));
        }

        let owner_org_predicate = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "owner_org_id = CAST(? AS UUID)"
        } else {
            "owner_org_id = ?"
        };
        let intent_template = format!(
            r#"
            SELECT id, branch_id, idempotency_token
            FROM resource_intents
            WHERE {owner_org_predicate}
              AND provider = 'zfs'
              AND resource_kind = ?
              AND planned_name = ?
              AND resource_identity = ?
              AND state IN ('running', 'terminating', 'terminated')
            LIMIT 1
            "#,
        );
        let intent_sql = portable_conn(tx.as_mut(), &intent_template);
        let Some(intent) = sqlx::query(&intent_sql)
            .bind(self.tenant.org_id().as_str())
            .bind(ZFS_STARTING_POINT_CLOSURE_KIND)
            .bind(&closure_identity)
            .bind(&closure_identity)
            .fetch_optional(tx.as_mut())
            .await?
        else {
            tx.rollback().await?;
            return Err(crate::Error::generic(
                "refusing ZFS starting-point deletion without exact tenant-owned closure authority",
            ));
        };
        let intent_id = intent.try_get::<String, _>("id")?;
        let branch_id = intent.try_get::<String, _>("branch_id")?;
        let idempotency_token = intent.try_get::<String, _>("idempotency_token")?;

        let branch_lock_sql = portable_conn(
            tx.as_mut(),
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = ?",
        );
        if sqlx::query(&branch_lock_sql)
            .bind(&branch_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Err(crate::Error::generic(format!(
                "published ZFS starting-point closure owns missing branch '{branch_id}'"
            )));
        }

        let claim_token = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string();
        let claim_sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE starting_points
            SET status = 'tombstone', tombstoned_at = ?, updated_at = ?
            WHERE id = ?
              AND CAST(org_id AS TEXT) = ?
              AND status = 'active'
              AND NOT EXISTS (
                  SELECT 1
                  FROM sessions
                  WHERE CAST(sessions.org_id AS TEXT) = ?
                    -- `finished` is on this list because it means the
                    -- session's resources are still held; see
                    -- `starting_point_in_use`. `reclaimed` is not, because it
                    -- means they were given back.
                    -- `stopped` and `interrupted` are on it for the reason
                    -- `starting_point_in_use` gives: dormant, resumable,
                    -- nothing released (SS-6).
                    AND sessions.status IN (
                        'queued', 'provisioning', 'running', 'pausing',
                        'paused', 'resuming', 'stopping', 'stopped',
                        'interrupted', 'finished', 'paused_by_budget'
                    )
                    AND (
                        sessions.base_snapshot_id = starting_points.id
                        OR (
                            starting_points.artifact_identity IS NOT NULL
                            AND sessions.starting_point_artifact_identity =
                                starting_points.artifact_identity
                        )
                    )
              )
            "#,
        );
        if sqlx::query(&claim_sql)
            .bind(&claim_token)
            .bind(&claim_token)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Ok(None);
        }

        let terminate_template = format!(
            r#"
            UPDATE resource_intents
            SET state = CASE
                    WHEN state = 'terminated' THEN state
                    ELSE 'terminating'
                END,
                last_seen = CASE
                    WHEN state = 'terminated' THEN last_seen
                    ELSE ?
                END
            WHERE id = ?
              AND {owner_org_predicate}
              AND branch_id = ?
              AND idempotency_token = ?
              AND provider = 'zfs'
              AND resource_kind = ?
              AND planned_name = ?
              AND resource_identity = ?
              AND state IN ('running', 'terminating', 'terminated')
            "#,
        );
        let terminate_sql = portable_conn(tx.as_mut(), &terminate_template);
        if sqlx::query(&terminate_sql)
            .bind(&claim_token)
            .bind(&intent_id)
            .bind(self.tenant.org_id().as_str())
            .bind(&branch_id)
            .bind(&idempotency_token)
            .bind(ZFS_STARTING_POINT_CLOSURE_KIND)
            .bind(&closure_identity)
            .bind(&closure_identity)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Err(crate::Error::generic(
                "ZFS starting-point closure changed during atomic deletion claim",
            ));
        }

        tx.commit().await?;
        Ok(Some(DeleteZfsStartingPointClosureClaim {
            claim_token,
            intent_id,
            branch_id,
            idempotency_token,
            closure: closure.clone(),
        }))
    }

    /// Finalize an exact ZFS starting-point deletion after authoritative
    /// confirmation that both closure members are absent.
    pub async fn finalize_zfs_closure_delete(
        &self,
        id: &str,
        claim: &DeleteZfsStartingPointClosureClaim,
        confirmed_absent: bool,
    ) -> crate::Result<()> {
        if !confirmed_absent {
            return Err(crate::Error::generic(
                "refusing to finalize ZFS starting-point deletion without exact absence confirmation",
            ));
        }
        let closure_identity = claim.closure.to_resource_identity()?;
        let mut tx = self.begin_operation().await?;
        let owner_org_predicate = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "owner_org_id = CAST(? AS UUID)"
        } else {
            "owner_org_id = ?"
        };
        let now = crate::db_time::db_now_conn(&mut tx).await?;
        let intent_template = format!(
            r#"
            UPDATE resource_intents
            SET state = 'terminated',
                last_seen = CASE
                    WHEN state = 'terminated' THEN last_seen
                    ELSE ?
                END
            WHERE id = ?
              AND {owner_org_predicate}
              AND branch_id = ?
              AND idempotency_token = ?
              AND provider = 'zfs'
              AND resource_kind = ?
              AND planned_name = ?
              AND resource_identity = ?
              AND state IN ('terminating', 'terminated')
            "#,
        );
        let intent_sql = portable_conn(tx.as_mut(), &intent_template);
        if sqlx::query(&intent_sql)
            .bind(&now)
            .bind(&claim.intent_id)
            .bind(self.tenant.org_id().as_str())
            .bind(&claim.branch_id)
            .bind(&claim.idempotency_token)
            .bind(ZFS_STARTING_POINT_CLOSURE_KIND)
            .bind(&closure_identity)
            .bind(&closure_identity)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Err(crate::Error::generic(
                "ZFS starting-point closure lost exact terminating authority before finalization",
            ));
        }

        let metadata_sql = portable_conn(
            tx.as_mut(),
            r#"
            DELETE FROM starting_points
            WHERE id = ?
              AND CAST(org_id AS TEXT) = ?
              AND status = 'tombstone'
              AND tombstoned_at = ?
            "#,
        );
        if sqlx::query(&metadata_sql)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .bind(&claim.claim_token)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Err(crate::Error::generic(
                "ZFS starting-point metadata claim changed before finalization",
            ));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn insert_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        params: &CreateStartingPointParams,
        id: &str,
        ignore_existing_id: bool,
        created_at: Option<&str>,
    ) -> crate::Result<()> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let created_at = created_at.unwrap_or(&now);
        let org_id_expression = if crate::db_time::conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let conflict_clause = if ignore_existing_id {
            "ON CONFLICT (id) DO NOTHING"
        } else {
            ""
        };
        let template = format!(
            r#"
            INSERT INTO starting_points
                (id, org_id, kind, repo_url, base_commit, working_copy_patch,
                 storage_json, created_at, disk_usage_bytes, creation_duration_ms,
                 status, tombstoned_at, updated_at, artifact_json, artifact_kind,
                 artifact_identity, parent_artifact_identity, recipe_cache_key,
                 resolved_source_commit, source_ref, execution_environment_json,
                 architecture_json, provider_artifact_ref_json, artifact_size_bytes,
                 artifact_build_duration_ms, artifact_created_at, artifact_last_used_at,
                 artifact_use_count, retention_class)
            VALUES (?, {org_id_expression}, ?, ?, ?, ?, ?, ?, ?, ?, 'active', NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            {conflict_clause}
            "#,
        );
        let sql = portable_conn(conn, &template);
        sqlx::query(&sql)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .bind(&params.kind)
            .bind(&params.repo_url)
            .bind(&params.base_commit)
            .bind(params.working_copy_patch.as_deref())
            .bind(&params.storage_json)
            .bind(created_at)
            .bind(params.disk_usage_bytes)
            .bind(params.creation_duration_ms)
            .bind(&now)
            .bind(params.artifact.as_ref().map(|artifact| artifact.artifact_json.as_str()))
            .bind(params.artifact.as_ref().map(|artifact| artifact.artifact_kind.as_str()))
            .bind(params.artifact.as_ref().map(|artifact| artifact.artifact_identity.as_str()))
            .bind(
                params
                    .artifact
                    .as_ref()
                    .and_then(|artifact| artifact.parent_artifact_identity.as_deref()),
            )
            .bind(
                params
                    .artifact
                    .as_ref()
                    .and_then(|artifact| artifact.recipe_cache_key.as_deref()),
            )
            .bind(
                params
                    .artifact
                    .as_ref()
                    .map(|artifact| artifact.resolved_source_commit.as_str()),
            )
            .bind(params.artifact.as_ref().and_then(|artifact| artifact.source_ref.as_deref()))
            .bind(
                params
                    .artifact
                    .as_ref()
                    .map(|artifact| artifact.execution_environment_json.as_str()),
            )
            .bind(params.artifact.as_ref().map(|artifact| artifact.architecture_json.as_str()))
            .bind(
                params
                    .artifact
                    .as_ref()
                    .map(|artifact| artifact.provider_artifact_ref_json.as_str()),
            )
            .bind(params.artifact.as_ref().map(|artifact| artifact.artifact_size_bytes))
            .bind(params.artifact.as_ref().map(|artifact| artifact.artifact_build_duration_ms))
            .bind(params.artifact.as_ref().map(|artifact| artifact.artifact_created_at.as_str()))
            .bind(
                params
                    .artifact
                    .as_ref()
                    .and_then(|artifact| artifact.artifact_last_used_at.as_deref()),
            )
            .bind(params.artifact.as_ref().map(|artifact| artifact.artifact_use_count))
            .bind(params.artifact.as_ref().map(|artifact| artifact.retention_class.as_str()))
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Get an active starting point by its ID.
    ///
    /// Only returns the record if it belongs to the current tenant and has
    /// `status = 'active'`. Returns `None` for tombstoned or non-existent records.
    pub async fn get(&self, id: &str) -> crate::Result<Option<StartingPointRecord>> {
        let mut tx = self.begin_operation().await?;
        let record = self.get_on(tx.as_mut(), id, false).await?;
        tx.commit().await?;
        Ok(record)
    }

    async fn get_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        id: &str,
        include_tombstoned: bool,
    ) -> crate::Result<Option<StartingPointRecord>> {
        let status_predicate = if include_tombstoned {
            ""
        } else {
            "AND status = 'active'"
        };
        let template = format!(
            r#"
            SELECT id, kind, repo_url, base_commit, working_copy_patch, storage_json,
                   created_at, disk_usage_bytes, creation_duration_ms,
                   status, tombstoned_at, updated_at, last_used_at, use_count,
                   artifact_json, artifact_kind, artifact_identity,
                   parent_artifact_identity, recipe_cache_key, resolved_source_commit,
                   source_ref, execution_environment_json, architecture_json,
                   provider_artifact_ref_json, artifact_size_bytes,
                   artifact_build_duration_ms, artifact_created_at,
                   artifact_last_used_at, artifact_use_count, retention_class
            FROM starting_points
            WHERE id = ? AND CAST(org_id AS TEXT) = ? {status_predicate}
            "#,
        );
        let sql = portable_conn(conn, &template);
        let row = sqlx::query(&sql)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .fetch_optional(conn)
            .await?;

        row.map(|row| Self::map_row(&row)).transpose()
    }

    /// Get a starting point by ID regardless of its status (active or tombstoned).
    ///
    /// Useful for inspecting tombstoned records during diagnostics or self-healing checks.
    pub async fn get_including_tombstoned(
        &self,
        id: &str,
    ) -> crate::Result<Option<StartingPointRecord>> {
        let mut tx = self.begin_operation().await?;
        let record = self.get_on(tx.as_mut(), id, true).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Find active starting points by repository URL and commit.
    ///
    /// Optionally filters by `kind`. Only returns records with `status = 'active'`.
    pub async fn find_by_commit(
        &self,
        repo_url: &str,
        base_commit: &str,
        filter: &StartingPointFilter,
    ) -> crate::Result<Vec<StartingPointRecord>> {
        let mut tx = self.begin_operation().await?;
        let mut sql = String::from(
            "SELECT id, kind, repo_url, base_commit, working_copy_patch, storage_json, \
                    created_at, disk_usage_bytes, creation_duration_ms, \
                    status, tombstoned_at, updated_at, last_used_at, use_count, \
                    artifact_json, artifact_kind, artifact_identity, \
                    parent_artifact_identity, recipe_cache_key, resolved_source_commit, \
                    source_ref, execution_environment_json, architecture_json, \
                    provider_artifact_ref_json, artifact_size_bytes, \
                    artifact_build_duration_ms, artifact_created_at, \
                    artifact_last_used_at, artifact_use_count, retention_class \
             FROM starting_points \
             WHERE CAST(org_id AS TEXT) = ? AND repo_url = ? AND base_commit = ? AND status = 'active'",
        );

        if filter.kind.is_some() {
            sql.push_str(" AND kind = ?");
        }

        sql.push_str(" ORDER BY created_at DESC");

        if let Some(limit) = filter.limit {
            if !(0..=10000).contains(&limit) {
                return Err(crate::Error::generic("Invalid limit value"));
            }
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        let sql = portable_conn(tx.as_mut(), &sql);
        let mut query = sqlx::query(&sql);
        query = query.bind(self.tenant.org_id().as_str());
        query = query.bind(repo_url);
        query = query.bind(base_commit);

        if let Some(ref kind) = filter.kind {
            query = query.bind(kind);
        }

        let rows = query.fetch_all(tx.as_mut()).await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// Find a bounded set of active artifacts by repository and recipe key.
    ///
    /// Dependency-only Layer-3 selection uses this indexed lookup instead of
    /// scanning every historical starting point for a repository.
    pub async fn find_by_recipe_cache_key(
        &self,
        repo_url: &str,
        recipe_cache_key: &str,
        limit: u32,
    ) -> crate::Result<Vec<StartingPointRecord>> {
        if !(1..=100).contains(&limit) {
            return Err(crate::Error::generic(
                "Layer-3 recipe-cache lookup limit must be between 1 and 100",
            ));
        }
        let mut tx = self.begin_operation().await?;
        let template = format!(
            "SELECT id, kind, repo_url, base_commit, working_copy_patch, storage_json, \
                    created_at, disk_usage_bytes, creation_duration_ms, \
                    status, tombstoned_at, updated_at, last_used_at, use_count, \
                    artifact_json, artifact_kind, artifact_identity, \
                    parent_artifact_identity, recipe_cache_key, resolved_source_commit, \
                    source_ref, execution_environment_json, architecture_json, \
                    provider_artifact_ref_json, artifact_size_bytes, \
                    artifact_build_duration_ms, artifact_created_at, \
                    artifact_last_used_at, artifact_use_count, retention_class \
             FROM starting_points \
             WHERE CAST(org_id AS TEXT) = ? AND repo_url = ? \
               AND recipe_cache_key = ? AND status = 'active' \
             ORDER BY created_at DESC LIMIT {limit}",
        );
        let sql = portable_conn(tx.as_mut(), &template);
        let rows = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(repo_url)
            .bind(recipe_cache_key)
            .fetch_all(tx.as_mut())
            .await?;
        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// List active starting points for a given repository URL.
    ///
    /// Only returns records with `status = 'active'`, ordered by creation time descending.
    pub async fn list_by_repo(&self, repo_url: &str) -> crate::Result<Vec<StartingPointRecord>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, kind, repo_url, base_commit, working_copy_patch, storage_json,
                   created_at, disk_usage_bytes, creation_duration_ms,
                   status, tombstoned_at, updated_at, last_used_at, use_count,
                   artifact_json, artifact_kind, artifact_identity,
                   parent_artifact_identity, recipe_cache_key, resolved_source_commit,
                   source_ref, execution_environment_json, architecture_json,
                   provider_artifact_ref_json, artifact_size_bytes,
                   artifact_build_duration_ms, artifact_created_at,
                   artifact_last_used_at, artifact_use_count, retention_class
            FROM starting_points
            WHERE CAST(org_id AS TEXT) = ? AND repo_url = ? AND status = 'active'
            ORDER BY created_at DESC
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(repo_url)
            .fetch_all(tx.as_mut())
            .await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// List all active starting points across all repositories.
    ///
    /// Returns records in reverse chronological order (newest first). Only records
    /// with `status = 'active'` are included; tombstoned records are excluded.
    pub async fn list_all(&self) -> crate::Result<Vec<StartingPointRecord>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, kind, repo_url, base_commit, working_copy_patch, storage_json,
                   created_at, disk_usage_bytes, creation_duration_ms,
                   status, tombstoned_at, updated_at, last_used_at, use_count,
                   artifact_json, artifact_kind, artifact_identity,
                   parent_artifact_identity, recipe_cache_key, resolved_source_commit,
                   source_ref, execution_environment_json, architecture_json,
                   provider_artifact_ref_json, artifact_size_bytes,
                   artifact_build_duration_ms, artifact_created_at,
                   artifact_last_used_at, artifact_use_count, retention_class
            FROM starting_points
            WHERE CAST(org_id AS TEXT) = ? AND status = 'active'
            ORDER BY created_at DESC
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// List all starting points including tombstoned records.
    ///
    /// Unlike [`list_all`], this method returns records regardless of their status,
    /// including tombstoned entries. This is used by the GC reconciliation sweep to
    /// inspect all records and verify their backing snapshots.
    ///
    /// Returns records in reverse chronological order (newest first).
    pub async fn list_all_including_tombstoned(&self) -> crate::Result<Vec<StartingPointRecord>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, kind, repo_url, base_commit, working_copy_patch, storage_json,
                   created_at, disk_usage_bytes, creation_duration_ms,
                   status, tombstoned_at, updated_at, last_used_at, use_count,
                   artifact_json, artifact_kind, artifact_identity,
                   parent_artifact_identity, recipe_cache_key, resolved_source_commit,
                   source_ref, execution_environment_json, architecture_json,
                   provider_artifact_ref_json, artifact_size_bytes,
                   artifact_build_duration_ms, artifact_created_at,
                   artifact_last_used_at, artifact_use_count, retention_class
            FROM starting_points
            WHERE CAST(org_id AS TEXT) = ?
            ORDER BY created_at DESC
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .fetch_all(tx.as_mut())
            .await?;

        let mut result = Vec::new();
        for row in rows {
            result.push(Self::map_row(&row)?);
        }
        tx.commit().await?;
        Ok(result)
    }

    /// Hard-delete a starting point by ID.
    ///
    /// Only deletes the record if it belongs to the current tenant. Silently succeeds
    /// (0 rows affected) if the record does not exist or belongs to a different tenant.
    pub async fn delete(&self, id: &str) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM starting_points WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        sqlx::query(&sql)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Mark a starting point as tombstoned.
    ///
    /// This is the self-healing path: when a higher layer discovers that the backing
    /// snapshot no longer exists, it calls this method to soft-delete the record.
    /// Tombstoned records are excluded from all normal read operations but retained
    /// for auditing until `purge_tombstoned` removes them.
    pub async fn set_tombstone(&self, id: &str) -> crate::Result<()> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE starting_points
            SET status = 'tombstone', tombstoned_at = ?, updated_at = ?
            WHERE id = ? AND CAST(org_id AS TEXT) = ?
            "#,
        );
        sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Atomically claim an active starting point for garbage collection.
    ///
    /// The transition is refused when an active or resumable session in the
    /// same tenant references either this record ID or its immutable artifact
    /// identity, or when the persisted artifact identity no longer matches the
    /// caller's inspected value. GC must perform this transition before
    /// deleting provider state: it serializes a concurrent launch's durable
    /// session insert against artifact deletion, so exactly one side can
    /// proceed without acting on stale ownership metadata.
    pub async fn claim_for_gc_if_not_in_use(
        &self,
        id: &str,
        expected_artifact_identity: Option<&str>,
    ) -> crate::Result<Option<String>> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string();
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE starting_points
            SET status = 'tombstone', tombstoned_at = ?, updated_at = ?
            WHERE id = ?
              AND CAST(org_id AS TEXT) = ?
              AND status = 'active'
              AND COALESCE(artifact_identity, '') = COALESCE(?, '')
              AND NOT EXISTS (
                  SELECT 1
                  FROM sessions
                  WHERE CAST(sessions.org_id AS TEXT) = ?
                    -- `finished` is on this list because it means the
                    -- session's resources are still held; see
                    -- `starting_point_in_use`. `reclaimed` is not, because it
                    -- means they were given back.
                    -- `stopped` and `interrupted` are on it for the reason
                    -- `starting_point_in_use` gives: dormant, resumable,
                    -- nothing released (SS-6).
                    AND sessions.status IN (
                        'queued', 'provisioning', 'running', 'pausing',
                        'paused', 'resuming', 'stopping', 'stopped',
                        'interrupted', 'finished', 'paused_by_budget'
                    )
                    AND (
                        sessions.base_snapshot_id = starting_points.id
                        OR (
                            starting_points.artifact_identity IS NOT NULL
                            AND sessions.starting_point_artifact_identity =
                                starting_points.artifact_identity
                        )
                    )
              )
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .bind(expected_artifact_identity)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok((result.rows_affected() == 1).then_some(now))
    }

    /// Restore an exact garbage-collection claim after provider deletion fails.
    ///
    /// The token is the tombstone timestamp returned by
    /// [`Self::claim_for_gc_if_not_in_use`]. Matching both status and token
    /// prevents a failed collector from resurrecting a row that another actor
    /// subsequently changed.
    pub async fn restore_gc_claim(&self, id: &str, claim_token: &str) -> crate::Result<bool> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string();
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE starting_points
            SET status = 'active', tombstoned_at = NULL, updated_at = ?
            WHERE id = ?
              AND CAST(org_id AS TEXT) = ?
              AND status = 'tombstone'
              AND tombstoned_at = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(&now)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .bind(claim_token)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Hard-delete a starting point only while the caller still owns the exact
    /// garbage-collection claim returned by [`Self::claim_for_gc_if_not_in_use`].
    ///
    /// Provider cleanup must use this compare-and-delete operation instead of
    /// [`Self::delete`]. A record can change after provider state is inspected;
    /// matching the tombstone token prevents a stale collector from deleting a
    /// row whose ownership has since changed.
    pub async fn delete_gc_claim(&self, id: &str, claim_token: &str) -> crate::Result<bool> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            DELETE FROM starting_points
            WHERE id = ?
              AND CAST(org_id AS TEXT) = ?
              AND status = 'tombstone'
              AND tombstoned_at = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .bind(claim_token)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Purge tombstoned records older than the given retention period.
    ///
    /// Deletes all records in the current tenant where `status = 'tombstone'` and
    /// `tombstoned_at` is older than `retention_days` days ago. Pass `retention_days = 0`
    /// to purge *all* tombstoned records regardless of age.
    ///
    /// Returns the number of records deleted.
    pub async fn purge_tombstoned(&self, retention_days: u32) -> crate::Result<u64> {
        let cutoff = if retention_days == 0 {
            // A far-future timestamp ensures all tombstoned records match.
            "9999-12-31T23:59:59.999Z".to_string()
        } else {
            let cutoff_time =
                chrono::Utc::now() - chrono::Duration::days(i64::from(retention_days));
            cutoff_time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
        };

        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            DELETE FROM starting_points
            WHERE CAST(org_id AS TEXT) = ? AND status = 'tombstone' AND tombstoned_at <= ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&cutoff)
            .execute(tx.as_mut())
            .await?;
        let rows_affected = result.rows_affected();
        tx.commit().await?;
        Ok(rows_affected)
    }

    /// Map a database row to a `StartingPointRecord`.
    ///
    /// Expects columns in the order returned by the standard SELECT list:
    ///   id(0), kind(1), repo_url(2), base_commit(3), working_copy_patch(4),
    ///   storage_json(5), created_at(6), disk_usage_bytes(7), creation_duration_ms(8),
    ///   status(9), tombstoned_at(10), updated_at(11), last_used_at(12), use_count(13),
    ///   artifact_json(14), artifact_kind(15), artifact_identity(16),
    ///   parent_artifact_identity(17), recipe_cache_key(18), resolved_source_commit(19),
    ///   source_ref(20), execution_environment_json(21), architecture_json(22),
    ///   provider_artifact_ref_json(23), artifact_size_bytes(24),
    ///   artifact_build_duration_ms(25), artifact_created_at(26),
    ///   artifact_last_used_at(27), artifact_use_count(28), retention_class(29)
    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<StartingPointRecord> {
        Ok(StartingPointRecord {
            id: row.try_get(0)?,
            kind: row.try_get(1)?,
            repo_url: row.try_get(2)?,
            base_commit: row.try_get(3)?,
            working_copy_patch: row.try_get(4)?,
            storage_json: row.try_get(5)?,
            created_at: row.try_get(6)?,
            disk_usage_bytes: row.try_get(7)?,
            creation_duration_ms: row.try_get(8)?,
            status: row.try_get(9)?,
            tombstoned_at: row.try_get(10)?,
            updated_at: row.try_get(11)?,
            last_used_at: row.try_get(12)?,
            use_count: row.try_get(13)?,
            artifact_json: row.try_get(14)?,
            artifact_kind: row.try_get(15)?,
            artifact_identity: row.try_get(16)?,
            parent_artifact_identity: row.try_get(17)?,
            recipe_cache_key: row.try_get(18)?,
            resolved_source_commit: row.try_get(19)?,
            source_ref: row.try_get(20)?,
            execution_environment_json: row.try_get(21)?,
            architecture_json: row.try_get(22)?,
            provider_artifact_ref_json: row.try_get(23)?,
            artifact_size_bytes: row.try_get(24)?,
            artifact_build_duration_ms: row.try_get(25)?,
            artifact_created_at: row.try_get(26)?,
            artifact_last_used_at: row.try_get(27)?,
            artifact_use_count: row.try_get(28)?,
            retention_class: row.try_get(29)?,
        })
    }

    /// Update the `created_at` timestamp of a starting point.
    ///
    /// This is primarily used by tests that need to backdate records to simulate
    /// aged entries. In production, the `created_at` timestamp is set once during
    /// insertion and never modified.
    pub async fn update_created_at(&self, id: &str, created_at: &str) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE starting_points SET created_at = ?, updated_at = ? \
             WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        sqlx::query(&sql)
            .bind(created_at)
            .bind(created_at)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Update the `tombstoned_at` timestamp of a tombstoned starting point.
    ///
    /// This is primarily used by tests that need to backdate tombstones to simulate
    /// aged tombstoned entries for retention-based purging.
    pub async fn update_tombstoned_at(&self, id: &str, tombstoned_at: &str) -> crate::Result<()> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE starting_points SET tombstoned_at = ?, updated_at = ? \
             WHERE id = ? AND CAST(org_id AS TEXT) = ? AND status = 'tombstone'",
        );
        sqlx::query(&sql)
            .bind(tombstoned_at)
            .bind(tombstoned_at)
            .bind(id)
            .bind(self.tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Record that a starting point was used to launch a session.
    ///
    /// This atomically increments `use_count` and updates `last_used_at`
    /// and `updated_at` to the current time. The operation is idempotent
    /// with respect to timestamps (calling it twice in quick succession
    /// simply increments the count twice).
    ///
    /// Only active records (not tombstoned) are updated. If the record does
    /// not exist or is tombstoned, this is a no-op (0 rows affected).
    pub async fn record_usage(&self, id: &str) -> crate::Result<()> {
        self.record_usage_matching_artifact(id, None).await?;
        Ok(())
    }

    /// Record use only while the active row still carries the expected
    /// immutable artifact identity.
    ///
    /// Launch paths use this compare-and-update form after validating the
    /// complete starting-point record. A `false` result means the record was
    /// removed, tombstoned, or replaced between validation and accounting, so
    /// the caller must fail closed instead of launching with stale provenance.
    pub async fn record_image_usage_if_matches(
        &self,
        id: &str,
        artifact_identity: &str,
    ) -> crate::Result<bool> {
        self.record_usage_matching_artifact(id, Some(artifact_identity)).await
    }

    async fn record_usage_matching_artifact(
        &self,
        id: &str,
        artifact_identity: Option<&str>,
    ) -> crate::Result<bool> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let mut tx = self.begin_operation().await?;
        let artifact_predicate = if artifact_identity.is_some() {
            " AND artifact_identity = ?"
        } else {
            ""
        };
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "UPDATE starting_points \
             SET use_count = use_count + 1, \
                 last_used_at = ?, \
                 artifact_use_count = CASE \
                     WHEN artifact_identity IS NULL THEN artifact_use_count \
                     ELSE COALESCE(artifact_use_count, 0) + 1 \
                 END, \
                 artifact_last_used_at = CASE \
                     WHEN artifact_identity IS NULL THEN artifact_last_used_at \
                     ELSE ? \
                 END, \
                 updated_at = ? \
             WHERE id = ? AND CAST(org_id AS TEXT) = ? AND status = 'active'{artifact_predicate}"
            ),
        );
        let mut query = sqlx::query(&sql)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(id)
            .bind(self.tenant.org_id().as_str());
        if let Some(artifact_identity) = artifact_identity {
            query = query.bind(artifact_identity);
        }
        let result = query.execute(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }
}

#[cfg(test)]
mod starting_point_store_tests {
    use super::*;
    use crate::{Database, tenant::TenantContext};

    struct ZfsPublicationFailureLog {
        path: std::path::PathBuf,
    }

    impl ZfsPublicationFailureLog {
        fn display(&self) -> std::path::Display<'_> {
            self.path.display()
        }

        fn record(&mut self, message: impl AsRef<str>) {
            use std::io::Write as _;

            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .expect("open ZFS publication test log");
            writeln!(file, "{}", message.as_ref()).expect("append ZFS publication test log");
        }
    }

    impl Drop for ZfsPublicationFailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "ZFS publication failure log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    fn zfs_publication_log(name: &str) -> ZfsPublicationFailureLog {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-local-db-zfs-publication");
        let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let log = ZfsPublicationFailureLog { path };
        std::fs::create_dir_all(&directory).expect("create ZFS publication test log directory");
        std::fs::write(&log.path, format!("test={name}\n"))
            .expect("create unique ZFS publication test log");
        log
    }

    fn zfs_closure(label: &str) -> ZfsStartingPointClosureIdentity {
        let dataset = format!("pool/work-ah_branch_{label}");
        ZfsStartingPointClosureIdentity::new(&dataset, format!("{dataset}@ah_snapshot_final"))
            .expect("construct valid test closure")
    }

    fn zfs_candidate_plan(
        branch_id: &str,
        token: &str,
        closure: &ZfsStartingPointClosureIdentity,
    ) -> crate::ResourceIntentPlan {
        crate::ResourceIntentPlan {
            branch_id: branch_id.to_string(),
            provider: crate::ResourceProvider::Zfs,
            resource_kind: ZFS_STARTING_POINT_CANDIDATE_KIND.to_string(),
            planned_name: closure.to_resource_identity().expect("serialize valid test closure"),
            idempotency_token: token.to_string(),
        }
    }

    fn zfs_starting_point_params(
        id: &str,
        closure: &ZfsStartingPointClosureIdentity,
    ) -> CreateStartingPointParams {
        CreateStartingPointParams {
            id: Some(id.to_string()),
            kind: "clean-clone".to_string(),
            repo_url: "https://example.invalid/zfs-publication.git".to_string(),
            base_commit: "0123456789abcdef".to_string(),
            working_copy_patch: None,
            storage_json: serde_json::to_string(
                &ah_domain_types::starting_point::StorageBackend::FsSnapshot {
                    snapshot_id: closure.snapshot.clone(),
                    provider_kind: ah_domain_types::fs_snapshots::SnapshotProviderKind::Zfs,
                    snapshot_meta: std::collections::HashMap::new(),
                },
            )
            .expect("serialize ZFS starting-point storage"),
            disk_usage_bytes: 0,
            creation_duration_ms: 5,
            artifact: None,
        }
    }

    async fn commit_zfs_candidate(
        db: &Database,
        store: &StartingPointStore,
        branch_id: &str,
        token: &str,
        closure: &ZfsStartingPointClosureIdentity,
    ) -> crate::ResourceIntent {
        crate::ResourceIntentStore::new(db.pool())
            .ensure_branch(branch_id)
            .await
            .expect("commit candidate ownership branch first");
        store
            .commit_zfs_candidate(&zfs_candidate_plan(branch_id, token, closure))
            .await
            .expect("commit organization-scoped ZFS candidate through production API")
    }

    fn zfs_candidate(
        intent_id: &str,
        branch_id: &str,
        token: &str,
        closure: &ZfsStartingPointClosureIdentity,
    ) -> PublishZfsStartingPointClosure {
        PublishZfsStartingPointClosure {
            intent_id: intent_id.to_string(),
            branch_id: branch_id.to_string(),
            idempotency_token: token.to_string(),
            closure: closure.clone(),
        }
    }

    async fn zfs_intent_state(
        db: &Database,
        intent_id: &str,
    ) -> (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
    ) {
        let sql = portable(
            db.pool(),
            r#"
            SELECT branch_id, provider, resource_kind, resource_identity,
                   CAST(owner_org_id AS TEXT) AS owner_org_id, state, last_seen
            FROM resource_intents
            WHERE id = ?
            "#,
        )
        .await
        .expect("adapt candidate-state query to database dialect");
        let row = sqlx::query(&sql)
            .bind(intent_id)
            .fetch_one(db.pool())
            .await
            .expect("read exact candidate state");
        (
            row.try_get("branch_id").expect("decode branch id"),
            row.try_get("provider").expect("decode provider"),
            row.try_get("resource_kind").expect("decode resource kind"),
            row.try_get("resource_identity").expect("decode resource identity"),
            row.try_get("owner_org_id").expect("decode owner org"),
            row.try_get("state").expect("decode state"),
            row.try_get("last_seen").expect("decode last seen"),
        )
    }

    #[tokio::test]
    async fn zfs_candidate_commit_requires_durable_branch_and_preserves_ordinary_callers() {
        let log = zfs_publication_log("candidate-write-ahead");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let starting_points = StartingPointStore::new(db.pool(), &tenant);
        let resources = crate::ResourceIntentStore::new(db.pool());
        let closure = zfs_closure("write-ahead");
        let plan = zfs_candidate_plan(
            "starting-point-candidate-write-ahead",
            "zfs-starting-point:candidate-write-ahead",
            &closure,
        );

        let missing = starting_points
            .commit_zfs_candidate(&plan)
            .await
            .expect_err("candidate must not create its ownership branch");
        assert!(
            missing.to_string().contains("branch must be committed"),
            "{missing}; log={}",
            log.display()
        );
        assert!(
            !resources.branch_exists(&plan.branch_id).await.unwrap(),
            "log={}",
            log.display()
        );
        assert!(
            resources.get_by_token(&plan.idempotency_token).await.unwrap().is_none(),
            "log={}",
            log.display()
        );

        resources.ensure_branch(&plan.branch_id).await.expect("commit branch boundary");
        let branch_before = resources
            .branch_last_seen(&plan.branch_id)
            .await
            .expect("read branch heartbeat")
            .expect("branch exists");
        let candidate = starting_points.commit_zfs_candidate(&plan).await.unwrap_or_else(|error| {
            panic!(
                "candidate write-ahead failed: {error}; log={}",
                log.display()
            )
        });
        let replay = starting_points.commit_zfs_candidate(&plan).await.unwrap_or_else(|error| {
            panic!(
                "candidate write-ahead replay failed: {error}; log={}",
                log.display()
            )
        });
        assert_eq!(candidate.id, replay.id, "log={}", log.display());
        assert_eq!(
            candidate,
            replay,
            "exact replay must return the unchanged row; log={}",
            log.display()
        );
        assert_eq!(
            resources.branch_last_seen(&plan.branch_id).await.unwrap().as_deref(),
            Some(branch_before.as_str()),
            "candidate commit and replay must not refresh the owning branch; log={}",
            log.display()
        );
        let owner = sqlx::query("SELECT owner_org_id FROM resource_intents WHERE id = ?")
            .bind(&candidate.id)
            .fetch_one(db.pool())
            .await
            .expect("read candidate owner");
        assert_eq!(
            owner.try_get::<String, _>("owner_org_id").unwrap(),
            tenant.org_id().as_str(),
            "log={}",
            log.display()
        );

        let ordinary = crate::ResourceIntentStore::new(db.pool());
        ordinary
            .ensure_branch("ordinary-resource-intent")
            .await
            .expect("create ordinary resource branch");
        let ordinary_intent = ordinary
            .commit_intent(&crate::ResourceIntentPlan {
                branch_id: "ordinary-resource-intent".to_string(),
                provider: crate::ResourceProvider::Zfs,
                resource_kind: "workspace-clone".to_string(),
                planned_name: "pool/work-ah_branch_ordinary".to_string(),
                idempotency_token: "zfs-workspace:ordinary-resource-intent".to_string(),
            })
            .await
            .expect("ordinary ResourceIntentStore commit remains compatible");
        let owner = sqlx::query("SELECT owner_org_id FROM resource_intents WHERE id = ?")
            .bind(&ordinary_intent.id)
            .fetch_one(db.pool())
            .await
            .expect("read ordinary intent owner");
        assert!(
            owner.try_get::<Option<String>, _>("owner_org_id").unwrap().is_none(),
            "ordinary intents must remain unscoped; log={}",
            log.display()
        );

        let conflicting = zfs_candidate_plan(
            "ordinary-resource-intent",
            "zfs-workspace:ordinary-resource-intent",
            &zfs_closure("ordinary-conflict"),
        );
        let conflict = starting_points
            .commit_zfs_candidate(&conflicting)
            .await
            .expect_err("candidate must not adopt an unscoped token");
        assert!(
            conflict.to_string().contains("foreign, mismatched"),
            "{conflict}; log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &ordinary_intent.id).await.4,
            None,
            "conflict must leave ordinary intent unscoped; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_candidate_commit_rejects_invalid_plans_without_mutation() {
        let log = zfs_publication_log("candidate-plan-validation");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let resources = crate::ResourceIntentStore::new(db.pool());
        let branch = "starting-point-candidate-validation";
        resources.ensure_branch(branch).await.expect("commit ownership branch");
        let branch_before = resources
            .branch_last_seen(branch)
            .await
            .expect("read branch heartbeat")
            .expect("branch exists");
        let closure = zfs_closure("candidate-plan-validation");
        let base = zfs_candidate_plan(
            branch,
            "zfs-starting-point:candidate-plan-validation",
            &closure,
        );

        let mut wrong_provider = base.clone();
        wrong_provider.provider = crate::ResourceProvider::Cloud;
        let mut wrong_kind = base.clone();
        wrong_kind.resource_kind = "workspace-clone".to_string();
        let mut padded_branch = base.clone();
        padded_branch.branch_id = format!(" {branch}");
        let mut blank_identity = base.clone();
        blank_identity.planned_name.clear();
        let mut padded_token = base.clone();
        padded_token.idempotency_token.push(' ');
        let mut noncanonical_identity = base.clone();
        noncanonical_identity.planned_name = format!(
            r#"{{"snapshot":"{}","dataset":"{}"}}"#,
            closure.snapshot, closure.dataset
        );

        for (label, expected, plan) in [
            ("provider", "requires provider 'zfs'", wrong_provider),
            ("kind", "requires provider 'zfs'", wrong_kind),
            ("branch", "complete exact plan", padded_branch),
            ("identity", "complete exact plan", blank_identity),
            ("token", "complete exact plan", padded_token),
            ("canonical identity", "not canonical", noncanonical_identity),
        ] {
            let error = store
                .commit_zfs_candidate(&plan)
                .await
                .expect_err("invalid candidate plan must fail closed");
            assert!(
                error.to_string().contains(expected),
                "{label}: {error}; log={}",
                log.display()
            );
        }

        let intent_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM resource_intents")
            .fetch_one(db.pool())
            .await
            .expect("count candidate intents");
        assert_eq!(intent_count, 0, "log={}", log.display());
        assert_eq!(
            resources.branch_last_seen(branch).await.unwrap().as_deref(),
            Some(branch_before.as_str()),
            "rejected plans must not refresh the ownership branch; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_candidate_commit_rejects_foreign_and_changed_replays_without_mutation() {
        let log = zfs_publication_log("candidate-replay-authority");
        let db = Database::open_in_memory().await.expect("open test database");
        let owner = TenantContext::default();
        let foreign = TenantContext::new(
            crate::tenant::TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb")
                .expect("valid foreign tenant id"),
        );
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'Foreign', 'foreign-zfs-candidate', 'active')",
        )
        .bind(foreign.org_id().as_str())
        .execute(db.pool())
        .await
        .expect("insert foreign organization");
        let branch = "starting-point-candidate-authority";
        let token = "zfs-starting-point:candidate-authority";
        let closure = zfs_closure("candidate-authority");
        let owner_store = StartingPointStore::new(db.pool(), &owner);
        let intent = commit_zfs_candidate(&db, &owner_store, branch, token, &closure).await;
        let before = zfs_intent_state(&db, &intent.id).await;

        let foreign_error = StartingPointStore::new(db.pool(), &foreign)
            .commit_zfs_candidate(&zfs_candidate_plan(branch, token, &closure))
            .await
            .expect_err("foreign tenant must not adopt exact token");
        assert!(
            foreign_error.to_string().contains("foreign"),
            "{foreign_error}; log={}",
            log.display()
        );

        crate::ResourceIntentStore::new(db.pool())
            .ensure_branch("starting-point-candidate-other-branch")
            .await
            .expect("commit alternate branch");
        for (label, plan) in [
            (
                "branch",
                zfs_candidate_plan("starting-point-candidate-other-branch", token, &closure),
            ),
            (
                "identity",
                zfs_candidate_plan(branch, token, &zfs_closure("candidate-other-identity")),
            ),
        ] {
            let error = owner_store
                .commit_zfs_candidate(&plan)
                .await
                .expect_err("mismatched replay must fail");
            assert!(
                error.to_string().contains("mismatched"),
                "{label}: {error}; log={}",
                log.display()
            );
        }
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await,
            before,
            "all token conflicts must be read-only; log={}",
            log.display()
        );

        sqlx::query("UPDATE resource_intents SET state = 'failed' WHERE id = ?")
            .bind(&intent.id)
            .execute(db.pool())
            .await
            .expect("change candidate state");
        let changed = zfs_intent_state(&db, &intent.id).await;
        let state_error = owner_store
            .commit_zfs_candidate(&zfs_candidate_plan(branch, token, &closure))
            .await
            .expect_err("changed candidate cannot be replayed");
        assert!(
            state_error.to_string().contains("non-creating"),
            "{state_error}; log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await,
            changed,
            "rejected replay must not restore or mutate state; log={}",
            log.display()
        );
    }

    #[test]
    fn zfs_closure_identity_is_structured_canonical_and_exact() {
        let log = zfs_publication_log("closure-identity");
        let closure = zfs_closure("canonical");
        let encoded = closure.to_resource_identity().expect("encode closure");
        assert_eq!(
            ZfsStartingPointClosureIdentity::from_resource_identity(&encoded).unwrap(),
            closure,
            "log={}",
            log.display()
        );
        for invalid in [
            "",
            r#"{"snapshot":"pool/work@snap","dataset":"pool/work"}"#,
            r#"{"dataset":"pool/work","snapshot":"pool/other@snap"}"#,
            r#"{"dataset":"pool/work","snapshot":"pool/work@snap","extra":true}"#,
        ] {
            assert!(
                ZfsStartingPointClosureIdentity::from_resource_identity(invalid).is_err(),
                "invalid identity accepted: {invalid}; log={}",
                log.display()
            );
        }
    }

    #[tokio::test]
    async fn zfs_starting_point_publication_commits_metadata_and_intent_together() {
        let log = zfs_publication_log("commit-atomicity");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let closure = zfs_closure("publish-commit");
        let intent = commit_zfs_candidate(
            &db,
            &store,
            "starting-point-publish-commit",
            "zfs-starting-point:publish-commit",
            &closure,
        )
        .await;

        let record = store
            .publish_zfs_closure(
                &zfs_starting_point_params("sp-zfs-publish-commit", &closure),
                chrono::DateTime::parse_from_rfc3339("2026-08-13T01:02:03.456Z")
                    .expect("parse fixed creation time")
                    .with_timezone(&chrono::Utc),
                &zfs_candidate(
                    &intent.id,
                    "starting-point-publish-commit",
                    "zfs-starting-point:publish-commit",
                    &closure,
                ),
            )
            .await
            .unwrap_or_else(|error| {
                panic!("atomic publication failed: {error}; log={}", log.display())
            });

        assert_eq!(record.id, "sp-zfs-publish-commit", "log={}", log.display());
        assert_eq!(
            record.created_at,
            "2026-08-13T01:02:03.456000000Z",
            "log={}",
            log.display()
        );
        let intent = sqlx::query(
            "SELECT resource_kind, resource_identity, state, owner_org_id FROM resource_intents WHERE id = ?",
        )
        .bind(&intent.id)
        .fetch_one(db.pool())
        .await
        .expect("read promoted intent");
        assert_eq!(
            intent.try_get::<String, _>("resource_kind").unwrap(),
            ZFS_STARTING_POINT_CLOSURE_KIND,
            "log={}",
            log.display()
        );
        assert_eq!(
            intent.try_get::<String, _>("resource_identity").unwrap(),
            closure.to_resource_identity().unwrap(),
            "log={}",
            log.display()
        );
        assert_eq!(intent.try_get::<String, _>("state").unwrap(), "running");
        assert_eq!(
            intent.try_get::<String, _>("owner_org_id").unwrap(),
            tenant.org_id().as_str()
        );
    }

    #[tokio::test]
    async fn zfs_starting_point_publication_rolls_back_on_metadata_or_promotion_failure() {
        let log = zfs_publication_log("rollback-atomicity");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let metadata_closure = zfs_closure("metadata-rollback");
        let metadata_intent = commit_zfs_candidate(
            &db,
            &store,
            "starting-point-metadata-rollback",
            "zfs-starting-point:metadata-rollback",
            &metadata_closure,
        )
        .await;
        let duplicate_id = "sp-zfs-duplicate-metadata";
        store
            .insert(&zfs_starting_point_params(duplicate_id, &metadata_closure))
            .await
            .expect("insert conflicting metadata row");
        let before_metadata_failure = zfs_intent_state(&db, &metadata_intent.id).await;
        store
            .publish_zfs_closure(
                &zfs_starting_point_params(duplicate_id, &metadata_closure),
                chrono::Utc::now(),
                &zfs_candidate(
                    &metadata_intent.id,
                    "starting-point-metadata-rollback",
                    "zfs-starting-point:metadata-rollback",
                    &metadata_closure,
                ),
            )
            .await
            .expect_err("metadata conflict must roll back publication");
        assert_eq!(
            zfs_intent_state(&db, &metadata_intent.id).await,
            before_metadata_failure,
            "metadata failure must not promote candidate; log={}",
            log.display()
        );

        let closure = zfs_closure("promotion-rollback");
        let intent = commit_zfs_candidate(
            &db,
            &store,
            "starting-point-promotion-rollback",
            "zfs-starting-point:promotion-rollback",
            &closure,
        )
        .await;
        sqlx::query(
            "CREATE TRIGGER reject_test_candidate_promotion BEFORE UPDATE OF resource_kind ON resource_intents BEGIN SELECT RAISE(ABORT, 'injected candidate promotion failure'); END",
        )
        .execute(db.pool())
        .await
        .expect("install deterministic promotion failure");

        let error = store
            .publish_zfs_closure(
                &zfs_starting_point_params("sp-zfs-publish-rollback", &closure),
                chrono::Utc::now(),
                &zfs_candidate(
                    &intent.id,
                    "starting-point-promotion-rollback",
                    "zfs-starting-point:promotion-rollback",
                    &closure,
                ),
            )
            .await
            .expect_err("injected promotion failure must reject publication");
        assert!(
            error.to_string().contains("injected candidate promotion failure"),
            "unexpected error: {error}; log={}",
            log.display()
        );
        assert!(
            store.get("sp-zfs-publish-rollback").await.unwrap().is_none(),
            "metadata insert must roll back with promotion; log={}",
            log.display()
        );
        let intent = sqlx::query(
            "SELECT resource_kind, resource_identity, state FROM resource_intents WHERE id = ?",
        )
        .bind(&intent.id)
        .fetch_one(db.pool())
        .await
        .expect("read rolled-back candidate");
        assert_eq!(
            intent.try_get::<String, _>("resource_kind").unwrap(),
            ZFS_STARTING_POINT_CANDIDATE_KIND
        );
        assert!(intent.try_get::<Option<String>, _>("resource_identity").unwrap().is_none());
        assert_eq!(intent.try_get::<String, _>("state").unwrap(), "creating");
    }

    #[tokio::test]
    async fn zfs_starting_point_publication_is_tenant_scoped() {
        let log = zfs_publication_log("tenant-isolation");
        let db = Database::open_in_memory().await.expect("open test database");
        let owner = TenantContext::default();
        let foreign = TenantContext::new(
            crate::tenant::TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb")
                .expect("valid foreign tenant id"),
        );
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'Foreign', 'foreign-zfs-publication', 'active')",
        )
        .bind(foreign.org_id().as_str())
        .execute(db.pool())
        .await
        .expect("insert foreign organization");
        let closure = zfs_closure("tenant");
        let owner_store = StartingPointStore::new(db.pool(), &owner);
        let intent = commit_zfs_candidate(
            &db,
            &owner_store,
            "starting-point-publish-tenant",
            "zfs-starting-point:publish-tenant",
            &closure,
        )
        .await;
        let foreign_store = StartingPointStore::new(db.pool(), &foreign);
        let conflicting_plan = zfs_candidate_plan(
            "starting-point-publish-tenant",
            "zfs-starting-point:publish-tenant",
            &closure,
        );
        let conflict = foreign_store
            .commit_zfs_candidate(&conflicting_plan)
            .await
            .expect_err("foreign organization must not adopt candidate token");
        assert!(
            conflict.to_string().contains("foreign"),
            "{conflict}; log={}",
            log.display()
        );
        let params = zfs_starting_point_params("sp-zfs-publish-tenant", &closure);
        let candidate = zfs_candidate(
            &intent.id,
            "starting-point-publish-tenant",
            "zfs-starting-point:publish-tenant",
            &closure,
        );
        let error = foreign_store
            .publish_zfs_closure(&params, chrono::Utc::now(), &candidate)
            .await
            .expect_err("foreign organization must not publish candidate");
        assert!(
            error.to_string().contains("foreign"),
            "{error}; log={}",
            log.display()
        );
        assert!(foreign_store.get(params.id.as_deref().unwrap()).await.unwrap().is_none());

        owner_store
            .publish_zfs_closure(&params, chrono::Utc::now(), &candidate)
            .await
            .unwrap_or_else(|error| {
                panic!("owner publication failed: {error}; log={}", log.display())
            });
        assert!(owner_store.get(params.id.as_deref().unwrap()).await.unwrap().is_some());
        assert!(foreign_store.get(params.id.as_deref().unwrap()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn zfs_starting_point_publication_rejects_every_changed_candidate_field() {
        let log = zfs_publication_log("candidate-validation");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let closure = zfs_closure("validation");
        let intent = commit_zfs_candidate(
            &db,
            &store,
            "starting-point-publish-validation",
            "zfs-starting-point:publish-validation",
            &closure,
        )
        .await;

        let absent_id = uuid::Uuid::new_v4().to_string();
        let cases = [
            zfs_candidate(
                &absent_id,
                "starting-point-publish-validation",
                "zfs-starting-point:publish-validation",
                &closure,
            ),
            zfs_candidate(
                &intent.id,
                "mismatched-branch",
                "zfs-starting-point:publish-validation",
                &closure,
            ),
            zfs_candidate(
                &intent.id,
                "starting-point-publish-validation",
                "mismatched-token",
                &closure,
            ),
            zfs_candidate(
                &intent.id,
                "starting-point-publish-validation",
                "zfs-starting-point:publish-validation",
                &zfs_closure("validation-mismatch"),
            ),
        ];
        for (index, candidate) in cases.iter().enumerate() {
            let id = format!("sp-zfs-invalid-{index}");
            let error = store
                .publish_zfs_closure(
                    &zfs_starting_point_params(&id, &candidate.closure),
                    chrono::Utc::now(),
                    candidate,
                )
                .await
                .expect_err("invalid candidate must reject publication");
            assert!(
                error.to_string().contains("absent, foreign, mismatched, or no longer creating"),
                "case {index}: {error}; log={}",
                log.display()
            );
            assert!(
                store.get(&id).await.unwrap().is_none(),
                "case {index}; log={}",
                log.display()
            );
        }

        for (index, mutation) in [
            "state = 'terminating'",
            "resource_identity = 'foreign-identity'",
            "resource_kind = 'foreign-kind'",
            "provider = 'cloud'",
        ]
        .iter()
        .enumerate()
        {
            let mutation_closure = zfs_closure(&format!("changed-row-{index}"));
            let mutation_branch = format!("starting-point-changed-row-{index}");
            let mutation_token = format!("zfs-starting-point:changed-row-{index}");
            let mutation_intent = commit_zfs_candidate(
                &db,
                &store,
                &mutation_branch,
                &mutation_token,
                &mutation_closure,
            )
            .await;
            sqlx::query(&format!(
                "UPDATE resource_intents SET {mutation} WHERE id = ?"
            ))
            .bind(&mutation_intent.id)
            .execute(db.pool())
            .await
            .expect("mutate exact candidate row");
            let changed = zfs_intent_state(&db, &mutation_intent.id).await;
            let id = format!("sp-zfs-changed-row-{index}");
            store
                .publish_zfs_closure(
                    &zfs_starting_point_params(&id, &mutation_closure),
                    chrono::Utc::now(),
                    &zfs_candidate(
                        &mutation_intent.id,
                        &mutation_branch,
                        &mutation_token,
                        &mutation_closure,
                    ),
                )
                .await
                .expect_err("changed candidate row must reject publication");
            assert!(
                store.get(&id).await.unwrap().is_none(),
                "case {index}; log={}",
                log.display()
            );
            assert_eq!(
                zfs_intent_state(&db, &mutation_intent.id).await,
                changed,
                "case {index}; log={}",
                log.display()
            );
        }
    }

    #[tokio::test]
    async fn zfs_starting_point_publication_rejects_invalid_authority_and_storage() {
        let log = zfs_publication_log("authority-and-storage-validation");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let closure = zfs_closure("input-validation");
        let branch = "starting-point-input-validation";
        let token = "zfs-starting-point:input-validation";
        let intent = commit_zfs_candidate(&db, &store, branch, token, &closure).await;
        let exact = zfs_candidate(&intent.id, branch, token, &closure);
        let before = zfs_intent_state(&db, &intent.id).await;

        let mut invalid_authorities = Vec::new();
        let mut blank_intent = exact.clone();
        blank_intent.intent_id = " ".to_string();
        invalid_authorities.push(blank_intent);
        let mut blank_branch = exact.clone();
        blank_branch.branch_id.clear();
        invalid_authorities.push(blank_branch);
        let mut blank_token = exact.clone();
        blank_token.idempotency_token = " token ".to_string();
        invalid_authorities.push(blank_token);
        for (index, authority) in invalid_authorities.iter().enumerate() {
            let id = format!("sp-zfs-invalid-authority-{index}");
            let error = store
                .publish_zfs_closure(
                    &zfs_starting_point_params(&id, &closure),
                    chrono::Utc::now(),
                    authority,
                )
                .await
                .expect_err("invalid authority must fail closed");
            assert!(
                error.to_string().contains("complete candidate authority"),
                "case {index}: {error}; log={}",
                log.display()
            );
        }
        let mut malformed_intent = exact.clone();
        malformed_intent.intent_id = "not-a-uuid".to_string();
        let malformed_error = store
            .publish_zfs_closure(
                &zfs_starting_point_params("sp-zfs-malformed-intent", &closure),
                chrono::Utc::now(),
                &malformed_intent,
            )
            .await
            .expect_err("malformed intent authority must fail closed");
        assert!(
            malformed_error.to_string().contains("valid candidate intent id"),
            "{malformed_error}; log={}",
            log.display()
        );

        let mut missing_id = zfs_starting_point_params("unused", &closure);
        missing_id.id = None;
        store
            .publish_zfs_closure(&missing_id, chrono::Utc::now(), &exact)
            .await
            .expect_err("metadata id is mandatory");

        let mut invalid_storage = zfs_starting_point_params("sp-zfs-invalid-storage", &closure);
        invalid_storage.storage_json = "not-json".to_string();
        store
            .publish_zfs_closure(&invalid_storage, chrono::Utc::now(), &exact)
            .await
            .expect_err("invalid storage JSON must fail closed");
        invalid_storage.storage_json = serde_json::to_string(
            &ah_domain_types::starting_point::StorageBackend::FsSnapshot {
                snapshot_id: closure.snapshot.clone(),
                provider_kind: ah_domain_types::fs_snapshots::SnapshotProviderKind::Git,
                snapshot_meta: std::collections::HashMap::new(),
            },
        )
        .unwrap();
        store
            .publish_zfs_closure(&invalid_storage, chrono::Utc::now(), &exact)
            .await
            .expect_err("non-ZFS storage must fail closed");
        invalid_storage.storage_json = serde_json::to_string(
            &ah_domain_types::starting_point::StorageBackend::FsSnapshot {
                snapshot_id: zfs_closure("other-storage").snapshot,
                provider_kind: ah_domain_types::fs_snapshots::SnapshotProviderKind::Zfs,
                snapshot_meta: std::collections::HashMap::new(),
            },
        )
        .unwrap();
        store
            .publish_zfs_closure(&invalid_storage, chrono::Utc::now(), &exact)
            .await
            .expect_err("wrong snapshot metadata must fail closed");

        assert_eq!(
            zfs_intent_state(&db, &intent.id).await,
            before,
            "invalid requests must not mutate candidate; log={}",
            log.display()
        );
        assert!(
            store.get("sp-zfs-invalid-storage").await.unwrap().is_none(),
            "log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_starting_point_publication_and_delete_round_trip_on_postgres() {
        let log = zfs_publication_log("postgres-round-trip");
        let url = std::env::var("DATABASE_URL")
            .expect("just test-rust-package must provide an ephemeral PostgreSQL DATABASE_URL");
        assert!(
            url.starts_with("postgres://") || url.starts_with("postgresql://"),
            "package test DATABASE_URL must target PostgreSQL; log={}",
            log.display()
        );
        let db = Database::open_postgres(&url, &crate::connection::PostgresConfig::default())
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "open migrated PostgreSQL database: {error}; log={}",
                    log.display()
                )
            });
        let tenant = TenantContext::default();
        // This unit exercises SQL dialect parity. Hosted request paths must use
        // `for_database` with an installed org-context provider; a bare test
        // database intentionally has no such serving authority.
        let store = StartingPointStore::new(db.pool(), &tenant);
        let unique = uuid::Uuid::new_v4().to_string();
        let branch = format!("starting-point-postgres-{unique}");
        let token = format!("zfs-starting-point:postgres-{unique}");
        let id = format!("sp-zfs-postgres-{unique}");
        let closure = zfs_closure(&format!("postgres-{unique}"));
        let intent = commit_zfs_candidate(&db, &store, &branch, &token, &closure).await;

        let record = store
            .publish_zfs_closure(
                &zfs_starting_point_params(&id, &closure),
                chrono::Utc::now(),
                &zfs_candidate(&intent.id, &branch, &token, &closure),
            )
            .await
            .unwrap_or_else(|error| {
                panic!("publish PostgreSQL closure: {error}; log={}", log.display())
            });
        assert_eq!(record.id, id, "log={}", log.display());
        let promoted = zfs_intent_state(&db, &intent.id).await;
        assert_eq!(
            promoted.2,
            ZFS_STARTING_POINT_CLOSURE_KIND,
            "log={}",
            log.display()
        );
        assert_eq!(
            promoted.3.as_deref(),
            Some(intent.planned_name.as_str()),
            "log={}",
            log.display()
        );
        assert_eq!(
            promoted.4.as_deref(),
            Some(tenant.org_id().as_str()),
            "log={}",
            log.display()
        );
        assert_eq!(promoted.5, "running", "log={}", log.display());

        let claim = store
            .claim_zfs_closure_for_delete(&id, &closure)
            .await
            .unwrap_or_else(|error| {
                panic!("claim PostgreSQL closure: {error}; log={}", log.display())
            })
            .unwrap_or_else(|| {
                panic!("PostgreSQL closure claim was fenced; log={}", log.display())
            });
        store
            .resource_intent_store()
            .mark_terminated(&intent.id, true)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "confirm PostgreSQL closure absent concurrently: {error}; log={}",
                    log.display()
                )
            });
        store
            .finalize_zfs_closure_delete(&id, &claim, true)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "finalize PostgreSQL closure: {error}; log={}",
                    log.display()
                )
            });
        assert!(
            store.get_including_tombstoned(&id).await.unwrap().is_none(),
            "PostgreSQL metadata and closure finalization must be atomic; log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await.5,
            "terminated",
            "log={}",
            log.display()
        );
    }

    async fn publish_test_zfs_closure(
        db: &Database,
        store: &StartingPointStore,
        label: &str,
    ) -> (
        String,
        ZfsStartingPointClosureIdentity,
        crate::ResourceIntent,
    ) {
        let id = format!("sp-zfs-delete-{label}");
        let branch = format!("starting-point-delete-{label}");
        let token = format!("zfs-starting-point:delete-{label}");
        let closure = zfs_closure(&format!("delete-{label}"));
        let intent = commit_zfs_candidate(db, store, &branch, &token, &closure).await;
        store
            .publish_zfs_closure(
                &zfs_starting_point_params(&id, &closure),
                chrono::Utc::now(),
                &zfs_candidate(&intent.id, &branch, &token, &closure),
            )
            .await
            .expect("publish deletion fixture");
        (id, closure, intent)
    }

    #[tokio::test]
    async fn zfs_closure_delete_claim_and_finalize_are_atomic_and_confirmed() {
        let log = zfs_publication_log("closure-delete-atomic");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let (id, closure, intent) = publish_test_zfs_closure(&db, &store, "atomic").await;

        let claim = store
            .claim_zfs_closure_for_delete(&id, &closure)
            .await
            .unwrap_or_else(|error| panic!("claim closure: {error}; log={}", log.display()))
            .unwrap_or_else(|| panic!("closure claim was fenced; log={}", log.display()));
        assert_eq!(claim.intent_id, intent.id, "log={}", log.display());
        assert_eq!(claim.closure, closure, "log={}", log.display());
        assert!(
            store.get(&id).await.unwrap().is_none(),
            "log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await.5,
            "terminating",
            "metadata claim and intent transition must commit together; log={}",
            log.display()
        );

        store
            .finalize_zfs_closure_delete(&id, &claim, false)
            .await
            .expect_err("confirmation is mandatory");
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await.5,
            "terminating",
            "unconfirmed finalization must preserve retry authority; log={}",
            log.display()
        );
        store
            .finalize_zfs_closure_delete(&id, &claim, true)
            .await
            .unwrap_or_else(|error| panic!("finalize closure: {error}; log={}", log.display()));
        assert!(
            store.get_including_tombstoned(&id).await.unwrap().is_none(),
            "metadata must be removed only with terminal intent; log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await.5,
            "terminated",
            "log={}",
            log.display()
        );
    }

    /// Reproduces SQLite's stale WAL snapshot failure, then proves the public
    /// delete-claim path takes writer authority before its authority reads.
    #[tokio::test]
    async fn zfs_closure_delete_claim_acquires_sqlite_writer_before_authority_reads() {
        let mut log = zfs_publication_log("closure-delete-sqlite-writer-first");
        let temp = tempfile::tempdir().expect("create file-backed SQLite test directory");
        let database_url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 3,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "open file-backed SQLite database: {error}; log={}",
                log.display()
            )
        });
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let (id, closure, intent) =
            publish_test_zfs_closure(&db, &store, "sqlite-writer-first").await;

        // Recreate the parent implementation's read-then-write ordering using
        // real independent pool connections. The contender commits after the
        // deferred transaction has established its WAL snapshot, making that
        // snapshot impossible to promote to a writer.
        let mut stale_reader = db.pool().begin().await.unwrap_or_else(|error| {
            panic!(
                "begin deferred SQLite reader: {error}; log={}",
                log.display()
            )
        });
        let observed_status: String =
            sqlx::query_scalar("SELECT status FROM starting_points WHERE id = ?")
                .bind(&id)
                .fetch_one(stale_reader.as_mut())
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "establish deferred WAL snapshot: {error}; log={}",
                        log.display()
                    )
                });
        assert_eq!(observed_status, "active", "log={}", log.display());
        let mut contender = db.pool().acquire().await.unwrap_or_else(|error| {
            panic!(
                "acquire independent SQLite contender: {error}; log={}",
                log.display()
            )
        });
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *contender)
            .await
            .expect("independent writer starts while deferred reader is active");
        sqlx::query("UPDATE resource_branches SET last_seen = ? WHERE id = ?")
            .bind("2099-01-01T00:00:00.000Z")
            .bind(&intent.branch_id)
            .execute(&mut *contender)
            .await
            .expect("independent writer updates durable authority root");
        sqlx::query("COMMIT")
            .execute(&mut *contender)
            .await
            .expect("independent writer commits after stale snapshot was established");
        let stale_promotion = sqlx::query("UPDATE starting_points SET updated_at = ? WHERE id = ?")
            .bind("2099-01-01T00:00:00.000Z")
            .bind(&id)
            .execute(stale_reader.as_mut())
            .await
            .expect_err("stale deferred WAL snapshot must not promote to a writer");
        let sqlite_code = stale_promotion
            .as_database_error()
            .and_then(|error| error.code())
            .map(|code| code.into_owned());
        assert_eq!(
            sqlite_code.as_deref(),
            Some("517"),
            "expected SQLITE_BUSY_SNAPSHOT from stale WAL promotion, got {stale_promotion}; log={}",
            log.display()
        );
        log.record(format!(
            "deferred reader reproduced stale WAL promotion failure code={}",
            sqlite_code.as_deref().unwrap_or("missing")
        ));
        stale_reader.rollback().await.expect("release stale reader transaction");
        drop(contender);

        // Observe statement ordering through ordinary SQLite trigger semantics.
        // The trigger fires only for the active-to-active no-op update; the
        // later active-to-tombstone claim transition cannot satisfy it. This
        // keeps the test on the real public operation with no test-only hook.
        sqlx::query("CREATE TABLE zfs_claim_writer_first_probe (starting_point_id TEXT NOT NULL)")
            .execute(db.pool())
            .await
            .expect("create writer-first ordering probe");
        sqlx::query(
            r#"
            CREATE TRIGGER zfs_claim_writer_first_probe_trigger
            BEFORE UPDATE OF status ON starting_points
            WHEN OLD.status = 'active' AND NEW.status = 'active'
            BEGIN
                INSERT INTO zfs_claim_writer_first_probe (starting_point_id) VALUES (OLD.id);
            END
            "#,
        )
        .execute(db.pool())
        .await
        .expect("install writer-first ordering probe");

        let claim = store
            .claim_zfs_closure_for_delete(&id, &closure)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "production delete claim after contention probe: {error}; log={}",
                    log.display()
                )
            })
            .unwrap_or_else(|| {
                panic!(
                    "delete claim was unexpectedly fenced; log={}",
                    log.display()
                )
            });
        assert_eq!(claim.intent_id, intent.id, "log={}", log.display());
        let writer_first_hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM zfs_claim_writer_first_probe WHERE starting_point_id = ?",
        )
        .bind(&id)
        .fetch_one(db.pool())
        .await
        .expect("read writer-first ordering probe");
        assert_eq!(
            writer_first_hits,
            1,
            "the public claim must lock active metadata before authority reads; log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await.5,
            "terminating",
            "writer-first claim must preserve the atomic intent transition; log={}",
            log.display()
        );
        store
            .finalize_zfs_closure_delete(&id, &claim, true)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "finalize writer-first claim: {error}; log={}",
                    log.display()
                )
            });
        assert!(
            store.get_including_tombstoned(&id).await.unwrap().is_none(),
            "writer-first claim must remain fully finalizable; log={}",
            log.display()
        );
        log.record("production claim and finalization completed after contention probe");
    }

    #[tokio::test]
    async fn zfs_closure_delete_failure_restores_retryable_exact_authority() {
        let log = zfs_publication_log("closure-delete-retry");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let (id, closure, intent) = publish_test_zfs_closure(&db, &store, "retry").await;

        let first = store
            .claim_zfs_closure_for_delete(&id, &closure)
            .await
            .expect("first claim")
            .expect("first claim authority");
        assert!(
            store.restore_gc_claim(&id, &first.claim_token).await.unwrap(),
            "exact failed-cleanup claim must restore metadata; log={}",
            log.display()
        );
        assert!(
            store.get(&id).await.unwrap().is_some(),
            "log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await.5,
            "terminating",
            "restoring metadata must not revoke substrate teardown state; log={}",
            log.display()
        );

        let retry = store
            .claim_zfs_closure_for_delete(&id, &closure)
            .await
            .expect("retry claim")
            .expect("retry authority");
        assert_ne!(
            retry.claim_token,
            first.claim_token,
            "each attempt needs independently fenced metadata authority; log={}",
            log.display()
        );
        assert!(
            !store.restore_gc_claim(&id, &first.claim_token).await.unwrap(),
            "stale cleanup must not restore a newer claim; log={}",
            log.display()
        );
        store
            .finalize_zfs_closure_delete(&id, &retry, true)
            .await
            .expect("finalize retry");
        assert_eq!(zfs_intent_state(&db, &intent.id).await.5, "terminated");
    }

    #[tokio::test]
    async fn zfs_closure_delete_accepts_concurrent_confirmed_reconciliation() {
        let log = zfs_publication_log("closure-delete-reconciler-race");
        let db = Database::open_in_memory().await.expect("open test database");
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let resources = store.resource_intent_store();

        let (direct_id, direct_closure, direct_intent) =
            publish_test_zfs_closure(&db, &store, "reconciler-direct").await;
        let direct_claim = store
            .claim_zfs_closure_for_delete(&direct_id, &direct_closure)
            .await
            .expect("claim direct-race closure")
            .expect("direct-race claim authority");
        resources
            .mark_terminated(&direct_intent.id, true)
            .await
            .expect("reconciler confirms direct-race closure absent");
        store
            .finalize_zfs_closure_delete(&direct_id, &direct_claim, true)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "finalize after concurrent reconciliation: {error}; log={}",
                    log.display()
                )
            });
        assert!(
            store.get_including_tombstoned(&direct_id).await.unwrap().is_none(),
            "confirmed concurrent cleanup must not strand metadata; log={}",
            log.display()
        );

        let (retry_id, retry_closure, retry_intent) =
            publish_test_zfs_closure(&db, &store, "reconciler-retry").await;
        let first_claim = store
            .claim_zfs_closure_for_delete(&retry_id, &retry_closure)
            .await
            .expect("claim retry-race closure")
            .expect("retry-race claim authority");
        resources
            .mark_terminated(&retry_intent.id, true)
            .await
            .expect("reconciler confirms retry-race closure absent");
        assert!(
            store
                .restore_gc_claim(&retry_id, &first_claim.claim_token)
                .await
                .expect("restore failed finalization claim"),
            "failed finalization must restore retryable metadata; log={}",
            log.display()
        );
        let retry_claim = store
            .claim_zfs_closure_for_delete(&retry_id, &retry_closure)
            .await
            .expect("retry claim after reconciler completion")
            .expect("terminated exact intent remains retry authority");
        assert_eq!(
            retry_claim.intent_id,
            retry_intent.id,
            "log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &retry_intent.id).await.5,
            "terminated",
            "retry claim must not revive terminal intent authority; log={}",
            log.display()
        );
        store
            .finalize_zfs_closure_delete(&retry_id, &retry_claim, true)
            .await
            .expect("finalize restored claim over terminated authority");
        assert!(
            store.get_including_tombstoned(&retry_id).await.unwrap().is_none(),
            "retry must finalize metadata after confirmed reconciliation; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn zfs_closure_delete_is_tenant_scoped_and_exact() {
        let log = zfs_publication_log("closure-delete-tenant-exact");
        let db = Database::open_in_memory().await.expect("open test database");
        let owner = TenantContext::default();
        let foreign = TenantContext::new(
            crate::TenantId::new("cccccccc-cccc-cccc-cccc-cccccccccccc")
                .expect("valid foreign tenant"),
        );
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'Foreign Delete', 'foreign-zfs-delete', 'active')",
        )
        .bind(foreign.org_id().as_str())
        .execute(db.pool())
        .await
        .expect("insert foreign organization");
        let owner_store = StartingPointStore::new(db.pool(), &owner);
        let (id, closure, intent) =
            publish_test_zfs_closure(&db, &owner_store, "tenant-exact").await;

        assert!(
            StartingPointStore::new(db.pool(), &foreign)
                .claim_zfs_closure_for_delete(&id, &closure)
                .await
                .expect("foreign claim")
                .is_none(),
            "foreign tenant must not observe deletion authority; log={}",
            log.display()
        );
        let mismatch = zfs_closure("delete-tenant-exact-mismatch");
        owner_store
            .claim_zfs_closure_for_delete(&id, &mismatch)
            .await
            .expect_err("mismatched closure must fail closed");
        assert!(
            owner_store.get(&id).await.unwrap().is_some(),
            "rejected claims must leave metadata active; log={}",
            log.display()
        );
        assert_eq!(
            zfs_intent_state(&db, &intent.id).await.5,
            "running",
            "rejected claims must leave the closure protected; log={}",
            log.display()
        );
    }

    /// SS-6 (`specs/Agent-Session-Supervision.md`): a `stopped` or an
    /// `interrupted` session is dormant and resumable, and neither releases
    /// its resources, so each still pins the starting point and the image
    /// artifact its clone came from. The outcome statuses (`completed`,
    /// `failed`, `cancelled`) and `reclaimed` still do not, or nothing would
    /// ever be collectable.
    ///
    /// Real SQLite database and the real store; no mocks.
    ///
    /// @tag session-lifecycle
    /// @tag session-supervision
    /// @spec specs/Agent-Session-Supervision.md
    #[tokio::test]
    async fn test_ss6_a_stopped_or_interrupted_session_still_pins_its_starting_point() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let sessions = SessionStore::new(db.pool(), &tenant);
        for (status, pins) in [
            ("stopped", true),
            ("interrupted", true),
            ("completed", false),
            ("failed", false),
            ("cancelled", false),
            ("reclaimed", false),
        ] {
            let session_id = format!("ss6-pin-{status}");
            let snapshot = format!("sp-ss6-{status}");
            let artifact = format!("sp-artifact-ss6-{status}");
            test_insert_minimal_session_row(db.pool(), &session_id, tenant.org_id().as_str())
                .await
                .expect("insert the session row");
            let mut record = sessions.get(&session_id).await.unwrap().unwrap();
            record.status = status.to_string();
            record.base_snapshot_id = Some(snapshot.clone());
            record.starting_point_artifact_identity = Some(artifact.clone());
            sessions.update(&record).await.unwrap();
            assert_eq!(
                sessions.starting_point_in_use(&snapshot).await.unwrap(),
                pins,
                "`{status}` and the starting point it holds"
            );
            assert_eq!(
                sessions.starting_point_artifact_in_use(&artifact).await.unwrap(),
                pins,
                "`{status}` and the image artifact it holds"
            );
        }
    }

    /// The destructive half of the SS-6 guard: the garbage collector's atomic
    /// tombstone claim (`claim_for_gc_if_not_in_use`) and the ZFS closure
    /// deletion claim (`claim_zfs_closure_for_delete`) each carry their own
    /// copy of the status list, and each must refuse a starting point that a
    /// `stopped` or `interrupted` session still holds, leave the record
    /// active, and take it once that session ends with an outcome.
    ///
    /// Real SQLite database and the real stores; no mocks.
    ///
    /// @tag session-lifecycle
    /// @tag session-supervision
    /// @spec specs/Agent-Session-Supervision.md
    #[tokio::test]
    async fn test_ss6_a_stopped_or_interrupted_session_refuses_the_tombstone_claims() {
        let log = zfs_publication_log("ss6-dormant-session-tombstone-claims");
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let sessions = SessionStore::new(db.pool(), &tenant);
        for status in ["stopped", "interrupted"] {
            // GC claim, by record id and by artifact identity.
            let id = format!("sp-ss6-gc-{status}");
            let identity = format!("sp-artifact-sha256-ss6-gc-{status}");
            store
                .insert(&CreateStartingPointParams {
                    id: Some(id.clone()),
                    kind: "clean-build".to_string(),
                    repo_url: "https://example.invalid/ss6.git".to_string(),
                    base_commit: format!("ss6-commit-{status}"),
                    working_copy_patch: None,
                    storage_json: serde_json::json!({
                        "type": "image-artifact",
                        "layer": 4,
                        "provider": "oci",
                        "reference": format!("registry.test/ss6-{status}:validated"),
                    })
                    .to_string(),
                    disk_usage_bytes: 4096,
                    creation_duration_ms: 1,
                    artifact: Some(CreateStartingPointArtifactParams {
                        artifact_json: serde_json::json!({"id": identity, "kind": "oci-image"})
                            .to_string(),
                        artifact_kind: "oci-image".to_string(),
                        artifact_identity: identity.clone(),
                        parent_artifact_identity: None,
                        recipe_cache_key: Some(format!("ss6-key-{status}")),
                        resolved_source_commit: format!("ss6-commit-{status}"),
                        source_ref: Some("refs/heads/dev".to_string()),
                        execution_environment_json: serde_json::json!({
                            "kind": "devcontainer",
                            "name": "docker",
                        })
                        .to_string(),
                        architecture_json: serde_json::json!({
                            "os": "linux",
                            "arch": std::env::consts::ARCH,
                        })
                        .to_string(),
                        provider_artifact_ref_json: serde_json::json!({
                            "provider": "oci",
                            "reference": format!("registry.test/ss6-{status}:validated"),
                            "metadata": {},
                        })
                        .to_string(),
                        artifact_size_bytes: 4096,
                        artifact_build_duration_ms: 1,
                        artifact_created_at: "2026-08-09T00:00:00Z".to_string(),
                        artifact_last_used_at: None,
                        artifact_use_count: 0,
                        retention_class: "cache".to_string(),
                    }),
                })
                .await
                .unwrap();
            let session_id = format!("session-ss6-gc-{status}");
            test_insert_minimal_session_row(db.pool(), &session_id, tenant.org_id().as_str())
                .await
                .unwrap();
            let mut session = sessions.get(&session_id).await.unwrap().unwrap();
            session.base_snapshot_id = Some(id.clone());
            session.starting_point_artifact_identity = Some(identity.clone());
            session.status = status.to_string();
            sessions.update(&session).await.unwrap();
            assert!(
                store.claim_for_gc_if_not_in_use(&id, Some(&identity)).await.unwrap().is_none(),
                "a `{status}` session is resumable and holds its clone, so the GC claim must \
                 be refused; log={}",
                log.display()
            );
            assert_eq!(store.get(&id).await.unwrap().unwrap().status, "active");
            session.status = "completed".to_string();
            sessions.update(&session).await.unwrap();
            assert!(
                store.claim_for_gc_if_not_in_use(&id, Some(&identity)).await.unwrap().is_some(),
                "an outcome releases the hold, so the claim must now succeed; log={}",
                log.display()
            );

            // ZFS closure deletion claim.
            let (zfs_id, closure, _intent) =
                publish_test_zfs_closure(&db, &store, &format!("ss6-{status}")).await;
            let zfs_session = format!("session-ss6-zfs-{status}");
            test_insert_minimal_session_row(db.pool(), &zfs_session, tenant.org_id().as_str())
                .await
                .unwrap();
            let mut holder = sessions.get(&zfs_session).await.unwrap().unwrap();
            holder.base_snapshot_id = Some(zfs_id.clone());
            holder.status = status.to_string();
            sessions.update(&holder).await.unwrap();
            assert!(
                store.claim_zfs_closure_for_delete(&zfs_id, &closure).await.unwrap().is_none(),
                "a `{status}` session still holds the ZFS closure; log={}",
                log.display()
            );
            assert!(
                store.get(&zfs_id).await.unwrap().is_some(),
                "the record stays active"
            );
            holder.status = "completed".to_string();
            sessions.update(&holder).await.unwrap();
            assert!(
                store.claim_zfs_closure_for_delete(&zfs_id, &closure).await.unwrap().is_some(),
                "an outcome releases the hold; log={}",
                log.display()
            );
        }
    }

    /// The garbage collector's atomic tombstone claim refuses a starting point
    /// a `finished` session is still holding, and takes it once that session
    /// is `reclaimed`.
    ///
    /// ## Why this is tested separately from the in-use predicates
    ///
    /// `SessionStore::starting_point_in_use` is advisory: `ah gc` consults it
    /// and skips. `claim_for_gc_if_not_in_use` is the one that *acts* — a
    /// single `UPDATE … SET status = 'tombstone' … AND NOT EXISTS (…)` whose
    /// own status list decides, inside the transaction, whether the row is
    /// taken. It is a second copy of the same list, in SQL, in a different
    /// `impl`, and a copy left behind is exactly the drift this milestone's
    /// whole blast radius is about: the advisory check would correctly refuse
    /// while the destructive one went ahead.
    ///
    /// So both halves of the asymmetry are asserted here against the claim
    /// itself: `finished` must refuse it (the clone is still on disk and the
    /// row is the only thing naming its origin), and `reclaimed` must allow
    /// it (the substrate went back, and a starting point nothing can ever
    /// collect is a leak).
    ///
    /// @tag session-lifecycle
    /// @tag session-supervision
    /// @spec specs/Agent-Session-Supervision.md
    /// @spec specs/Task-Resource-Management.md
    #[tokio::test]
    async fn a_finished_session_refuses_the_gc_tombstone_claim_and_a_reclaimed_one_allows_it() {
        let mut log = zfs_publication_log("gc-claim-resource-axis");
        log.record("starting the resource-axis GC claim test");
        let log_path = log.path.clone();
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let id = "sp-gc-resource-axis";
        let identity = "sp-artifact-sha256-gc-resource-axis";
        store
            .insert(&CreateStartingPointParams {
                id: Some(id.to_string()),
                kind: "clean-build".to_string(),
                repo_url: "https://example.invalid/gc-resource-axis.git".to_string(),
                base_commit: "gc-resource-axis-commit".to_string(),
                working_copy_patch: None,
                storage_json: serde_json::json!({
                    "type": "image-artifact",
                    "layer": 4,
                    "provider": "oci",
                    "reference": "registry.test/gc-resource-axis:validated",
                })
                .to_string(),
                disk_usage_bytes: 4096,
                creation_duration_ms: 1,
                artifact: Some(CreateStartingPointArtifactParams {
                    artifact_json: serde_json::json!({
                        "id": identity,
                        "kind": "oci-image",
                    })
                    .to_string(),
                    artifact_kind: "oci-image".to_string(),
                    artifact_identity: identity.to_string(),
                    parent_artifact_identity: None,
                    recipe_cache_key: Some("gc-resource-axis-key".to_string()),
                    resolved_source_commit: "gc-resource-axis-commit".to_string(),
                    source_ref: Some("refs/heads/dev".to_string()),
                    execution_environment_json: serde_json::json!({
                        "kind": "devcontainer",
                        "name": "docker",
                    })
                    .to_string(),
                    architecture_json: serde_json::json!({
                        "os": "linux",
                        "arch": std::env::consts::ARCH,
                    })
                    .to_string(),
                    provider_artifact_ref_json: serde_json::json!({
                        "provider": "oci",
                        "reference": "registry.test/gc-resource-axis:validated",
                        "metadata": {},
                    })
                    .to_string(),
                    artifact_size_bytes: 4096,
                    artifact_build_duration_ms: 1,
                    artifact_created_at: "2026-08-09T00:00:00Z".to_string(),
                    artifact_last_used_at: None,
                    artifact_use_count: 0,
                    retention_class: "cache".to_string(),
                }),
            })
            .await
            .unwrap();

        let session_id = "session-gc-resource-axis";
        test_insert_minimal_session_row(db.pool(), session_id, tenant_ctx.org_id().as_str())
            .await
            .unwrap();
        let sessions = SessionStore::new(db.pool(), &tenant_ctx);
        let mut session = sessions.get(session_id).await.unwrap().unwrap();
        session.base_snapshot_id = Some(id.to_string());
        session.starting_point_artifact_identity = Some(identity.to_string());

        // The work ended; the clone did not go anywhere. The collector must
        // lose the race, and the record must still be active afterwards --
        // a claim that failed but tombstoned anyway would be the same leak.
        session.status = "finished".to_string();
        sessions.update(&session).await.unwrap();
        log.record("the holding session now reads `finished`");
        assert!(
            store.claim_for_gc_if_not_in_use(id, Some(identity)).await.unwrap().is_none(),
            "a `finished` session is still holding its workspace, so the GC claim must be              refused; taking it tombstones the origin of a clone that is still on disk.              log={}",
            log_path.display()
        );
        assert_eq!(
            store.get(id).await.unwrap().unwrap().status,
            "active",
            "a refused claim must leave the record active; log={}",
            log_path.display()
        );

        // And now the resources have gone back. There is nothing left to
        // protect, and a starting point nothing can ever collect is a leak of
        // the opposite kind.
        session.status = "reclaimed".to_string();
        sessions.update(&session).await.unwrap();
        log.record("the holding session now reads `reclaimed`");
        let claim = store
            .claim_for_gc_if_not_in_use(id, Some(identity))
            .await
            .unwrap()
            .expect("`reclaimed` released the substrate, so the claim must succeed");
        assert!(
            !claim.is_empty(),
            "the claim token must name the persisted tombstone; log={}",
            log_path.display()
        );
        assert_eq!(
            store
                .get_including_tombstoned(id)
                .await
                .unwrap()
                .expect("the row is still there, tombstoned")
                .status,
            "tombstone",
            "the taken claim must have tombstoned the record; log={}",
            log_path.display()
        );
        assert!(
            store.get(id).await.unwrap().is_none(),
            "a tombstoned starting point must no longer resolve as live; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    async fn image_usage_compare_and_update_rejects_stale_identity_and_tombstone() {
        let mut log = zfs_publication_log("image-usage-compare-and-update");
        log.record("starting image usage compare-and-update test");
        let log_path = &log.path;
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let id = "sp-image-usage-compare";
        let identity = "sp-artifact-sha256-image-usage-compare";
        store
            .insert(&CreateStartingPointParams {
                id: Some(id.to_string()),
                kind: "clean-build".to_string(),
                repo_url: "https://example.invalid/image-usage.git".to_string(),
                base_commit: "image-usage-commit".to_string(),
                working_copy_patch: None,
                storage_json: serde_json::json!({
                    "type": "image-artifact",
                    "layer": 4,
                    "provider": "oci",
                    "reference": "registry.test/image-usage:validated",
                })
                .to_string(),
                disk_usage_bytes: 4096,
                creation_duration_ms: 1,
                artifact: Some(CreateStartingPointArtifactParams {
                    artifact_json: serde_json::json!({
                        "id": identity,
                        "kind": "oci-image",
                    })
                    .to_string(),
                    artifact_kind: "oci-image".to_string(),
                    artifact_identity: identity.to_string(),
                    parent_artifact_identity: None,
                    recipe_cache_key: Some("image-usage-key".to_string()),
                    resolved_source_commit: "image-usage-commit".to_string(),
                    source_ref: Some("refs/heads/dev".to_string()),
                    execution_environment_json: serde_json::json!({
                        "kind": "devcontainer",
                        "name": "docker",
                    })
                    .to_string(),
                    architecture_json: serde_json::json!({
                        "os": "linux",
                        "arch": std::env::consts::ARCH,
                    })
                    .to_string(),
                    provider_artifact_ref_json: serde_json::json!({
                        "provider": "oci",
                        "reference": "registry.test/image-usage:validated",
                        "metadata": {},
                    })
                    .to_string(),
                    artifact_size_bytes: 4096,
                    artifact_build_duration_ms: 1,
                    artifact_created_at: "2026-08-09T00:00:00Z".to_string(),
                    artifact_last_used_at: None,
                    artifact_use_count: 0,
                    retention_class: "cache".to_string(),
                }),
            })
            .await
            .unwrap();

        assert!(
            !store
                .record_image_usage_if_matches(id, "stale-artifact-identity")
                .await
                .unwrap(),
            "stale identity must not update usage; log={}",
            log_path.display()
        );
        let unchanged = store.get(id).await.unwrap().unwrap();
        assert_eq!(unchanged.use_count, 0, "log={}", log_path.display());
        assert!(
            store.record_image_usage_if_matches(id, identity).await.unwrap(),
            "active matching identity must update usage; log={}",
            log_path.display()
        );
        let used = store.get(id).await.unwrap().unwrap();
        assert_eq!(used.use_count, 1, "log={}", log_path.display());
        assert_eq!(
            used.artifact_use_count,
            Some(1),
            "log={}",
            log_path.display()
        );

        let session_id = "session-image-usage-compare";
        test_insert_minimal_session_row(db.pool(), session_id, tenant_ctx.org_id().as_str())
            .await
            .unwrap();
        let sessions = SessionStore::new(db.pool(), &tenant_ctx);
        let mut session = sessions.get(session_id).await.unwrap().unwrap();
        session.status = "provisioning".to_string();
        session.base_snapshot_id = Some(id.to_string());
        session.starting_point_artifact_identity = Some(identity.to_string());
        sessions.update(&session).await.unwrap();

        assert!(
            store
                .claim_for_gc_if_not_in_use(id, Some("stale-artifact-identity"))
                .await
                .unwrap()
                .is_none(),
            "a collector must not claim ownership that changed after inspection; log={}",
            log_path.display()
        );
        assert!(
            store.claim_for_gc_if_not_in_use(id, Some(identity)).await.unwrap().is_none(),
            "an active session must win the atomic GC claim race; log={}",
            log_path.display()
        );
        assert_eq!(
            store.get(id).await.unwrap().unwrap().status,
            "active",
            "a refused GC claim must preserve the active record; log={}",
            log_path.display()
        );

        session.status = "completed".to_string();
        sessions.update(&session).await.unwrap();
        let claim = store
            .claim_for_gc_if_not_in_use(id, Some(identity))
            .await
            .unwrap()
            .expect("GC must claim the record after its session becomes terminal");
        assert!(
            !claim.is_empty(),
            "GC must claim the record after its session becomes terminal; log={}",
            log_path.display()
        );
        assert!(
            !store.restore_gc_claim(id, "stale-gc-claim-token").await.unwrap(),
            "a stale collector must not restore another claim; log={}",
            log_path.display()
        );
        assert!(
            store.restore_gc_claim(id, &claim).await.unwrap(),
            "the exact GC claim must be restorable after provider failure; log={}",
            log_path.display()
        );
        let final_claim = store
            .claim_for_gc_if_not_in_use(id, Some(identity))
            .await
            .unwrap()
            .expect("restored active record must be claimable again");
        assert_ne!(
            final_claim,
            "stale-gc-claim-token",
            "claim tokens must identify the persisted tombstone; log={}",
            log_path.display()
        );
        assert!(
            !store.record_image_usage_if_matches(id, identity).await.unwrap(),
            "tombstoned artifacts must not be launch-accounted; log={}",
            log_path.display()
        );
        assert!(
            !store.delete_gc_claim(id, "stale-gc-claim-token").await.unwrap(),
            "a stale collector must not finalize another GC claim; log={}",
            log_path.display()
        );
        assert!(
            store.get_including_tombstoned(id).await.unwrap().is_some(),
            "a rejected finalization must preserve the claimed row; log={}",
            log_path.display()
        );
        assert!(
            store.delete_gc_claim(id, &final_claim).await.unwrap(),
            "the exact collector must be able to finalize its claim; log={}",
            log_path.display()
        );
        assert!(
            store.get_including_tombstoned(id).await.unwrap().is_none(),
            "exact claim finalization must remove the row; log={}",
            log_path.display()
        );
    }

    #[tokio::test]
    async fn starting_point_artifact_insert_recovers_from_duplicate_primary_key_race() {
        let temp = tempfile::tempdir().unwrap();
        let log_path = temp
            .path()
            .join("starting_point_artifact_insert_recovers_from_duplicate_primary_key_race.log");
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let artifact_identity = "sp-artifact-sha256-race";
        let params = CreateStartingPointParams {
            id: Some(artifact_identity.to_string()),
            kind: "clean-build".to_string(),
            repo_url: "https://github.com/agent-harbor/agent-harbor.git".to_string(),
            base_commit: "1234567890abcdef".to_string(),
            working_copy_patch: None,
            storage_json: serde_json::json!({
                "type": "image-artifact",
                "artifact_identity": artifact_identity,
            })
            .to_string(),
            disk_usage_bytes: 8192,
            creation_duration_ms: 250,
            artifact: Some(CreateStartingPointArtifactParams {
                artifact_json: serde_json::json!({
                    "id": artifact_identity,
                    "kind": "oci-image",
                })
                .to_string(),
                artifact_kind: "oci-image".to_string(),
                artifact_identity: artifact_identity.to_string(),
                parent_artifact_identity: Some("sp-artifact-sha256-parent".to_string()),
                recipe_cache_key: Some("recipe-cache-key-race".to_string()),
                resolved_source_commit: "1234567890abcdef".to_string(),
                source_ref: Some("refs/heads/dev".to_string()),
                execution_environment_json: serde_json::json!({
                    "kind": "devcontainer",
                    "name": "default",
                })
                .to_string(),
                architecture_json: serde_json::json!({
                    "os": "linux",
                    "arch": "x86_64",
                })
                .to_string(),
                provider_artifact_ref_json: serde_json::json!({
                    "provider": "oci",
                    "reference": "agent-harbor:test",
                })
                .to_string(),
                artifact_size_bytes: 8192,
                artifact_build_duration_ms: 250,
                artifact_created_at: "2026-07-10T00:00:00Z".to_string(),
                artifact_last_used_at: None,
                artifact_use_count: 0,
                retention_class: "cache".to_string(),
            }),
        };

        let initial = store.insert(&params).await.unwrap();
        let recovered =
            store.insert_or_get_existing_artifact(&params, artifact_identity).await.unwrap();

        std::fs::write(
            &log_path,
            format!(
                "initial_id={}\nrecovered_id={}\nartifact_identity={:?}\n",
                initial.id, recovered.id, recovered.artifact_identity
            ),
        )
        .unwrap();

        assert_eq!(
            recovered.id,
            initial.id,
            "duplicate insert should recover the existing artifact row; log={}",
            log_path.display()
        );
        assert_eq!(
            recovered.artifact_identity.as_deref(),
            Some(artifact_identity),
            "recovered row must be selected by artifact identity; log={}",
            log_path.display()
        );
    }
}

fn layer4_provider_metadata_reserved_key(key: &str) -> bool {
    matches!(
        key,
        "layer" | "recipe_name" | "mode" | "parent_artifact_identity"
    )
}

// =============================================================================
// Channel messages (Telegram / Slack / email chat history)
// =============================================================================

/// Direction of a channel message relative to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelMessageDirection {
    /// Sent by the human user, received by the agent.
    Inbound,
    /// Produced by the agent, delivered to the user via the channel.
    Outbound,
}

impl ChannelMessageDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
        }
    }
}

impl FromStr for ChannelMessageDirection {
    type Err = crate::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "inbound" => Ok(Self::Inbound),
            "outbound" => Ok(Self::Outbound),
            other => Err(crate::Error::generic(format!(
                "invalid channel message direction: {other}"
            ))),
        }
    }
}

/// One persisted message in a channel conversation (e.g. a Telegram chat).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMessageRecord {
    /// Auto-assigned row id; 0 prior to insert.
    pub id: i64,
    /// Channel type identifier (`"telegram"`, `"slack"`, ...).
    pub channel_type: String,
    /// Channel-specific conversation key (Telegram `chat_id`, Slack channel id).
    pub conversation_id: String,
    /// Platform-provided message id (Telegram `message_id`, ...). `None` for
    /// outbound rows the agent generated.
    pub external_message_id: Option<String>,
    /// Unix-seconds timestamp from the source platform (or wall clock for
    /// outbound).  Used for session-boundary detection and history queries.
    pub timestamp: i64,
    pub direction: ChannelMessageDirection,
    /// Platform sender identifier (e.g. Telegram username) or `"agent"`.
    pub sender: String,
    pub content: String,
    /// Soft link to the agent session that "owns" this message.  `None` when
    /// the row was persisted before a session was resolved.
    pub session_id: Option<String>,
    /// RFC3339 wall-clock timestamp recorded when the row was inserted, used
    /// to disambiguate ordering when `timestamp` collides.
    pub created_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct ChannelMessageFilter {
    pub channel_type: Option<String>,
    pub conversation_id: Option<String>,
    pub session_id: Option<String>,
    /// Inclusive lower bound on `timestamp`.
    pub since_timestamp: Option<i64>,
    /// Cap on the number of rows returned (most recent first when used).
    pub limit: Option<i64>,
}

/// Tenant-scoped store for channel-message history.
pub struct ChannelMessageStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    tenant: &'a crate::tenant::TenantContext,
}

impl<'a> ChannelMessageStore<'a> {
    pub fn new(pool: &'a AnyPool, tenant: &'a crate::tenant::TenantContext) -> Self {
        Self {
            pool,
            database: None,
            tenant,
        }
    }

    /// Construct a request-scoped message store backed by the typed database
    /// org-context authority. Channel supervisors use [`Self::new`] with their
    /// explicitly classified background database.
    pub fn for_database(
        database: &'a crate::Database,
        tenant: &'a crate::tenant::TenantContext,
    ) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            tenant,
        }
    }

    async fn begin_operation(&self) -> crate::Result<sqlx::Transaction<'a, Any>> {
        if let Some(database) = self.database {
            database.begin_tenant_tx(self.tenant.org_id().as_str()).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    /// Insert a message row and return its assigned id.
    pub async fn insert(&self, record: &ChannelMessageRecord) -> crate::Result<i64> {
        let now = chrono::Utc::now().to_rfc3339();
        let created_at = if record.created_at.is_empty() {
            &now
        } else {
            &record.created_at
        };

        let mut tx = self.begin_operation().await?;
        let org_id_expression = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let template = format!(
            r#"
            INSERT INTO channel_messages (
                org_id, channel_type, conversation_id, external_message_id,
                timestamp, direction, sender, content, session_id, created_at
            )
            VALUES ({org_id_expression}, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            RETURNING id
            "#,
        );
        let sql = portable_conn(tx.as_mut(), &template);
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(&record.channel_type)
            .bind(&record.conversation_id)
            .bind(&record.external_message_id)
            .bind(record.timestamp)
            .bind(record.direction.as_str())
            .bind(&record.sender)
            .bind(&record.content)
            .bind(&record.session_id)
            .bind(created_at)
            .fetch_one(tx.as_mut())
            .await?;

        let id: i64 = row.try_get(0)?;
        tx.commit().await?;
        Ok(id)
    }

    /// List messages matching `filter`, ordered by `timestamp` ascending.
    pub async fn list(
        &self,
        filter: &ChannelMessageFilter,
    ) -> crate::Result<Vec<ChannelMessageRecord>> {
        let mut tx = self.begin_operation().await?;
        let mut sql = String::from(
            r#"
            SELECT id, channel_type, conversation_id, external_message_id,
                   timestamp, direction, sender, content, session_id, created_at
            FROM channel_messages
            WHERE CAST(org_id AS TEXT) = ?
            "#,
        );
        if filter.channel_type.is_some() {
            sql.push_str(" AND channel_type = ?");
        }
        if filter.conversation_id.is_some() {
            sql.push_str(" AND conversation_id = ?");
        }
        if filter.session_id.is_some() {
            sql.push_str(" AND session_id = ?");
        }
        if filter.since_timestamp.is_some() {
            sql.push_str(" AND timestamp >= ?");
        }
        sql.push_str(" ORDER BY timestamp ASC, id ASC");
        if filter.limit.is_some() {
            sql.push_str(" LIMIT ?");
        }

        let sql = portable_conn(tx.as_mut(), &sql);
        let mut query = sqlx::query(&sql).bind(self.tenant.org_id().as_str());
        if let Some(ref ct) = filter.channel_type {
            query = query.bind(ct);
        }
        if let Some(ref conv) = filter.conversation_id {
            query = query.bind(conv);
        }
        if let Some(ref sid) = filter.session_id {
            query = query.bind(sid);
        }
        if let Some(ts) = filter.since_timestamp {
            query = query.bind(ts);
        }
        if let Some(limit) = filter.limit {
            query = query.bind(limit);
        }

        let rows = query.fetch_all(tx.as_mut()).await?;
        let records = rows.iter().map(Self::map_row).collect::<crate::Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(records)
    }

    /// Return the most recent message for a `(channel_type, conversation_id)`
    /// pair, or `None` if the conversation has no history.
    pub async fn latest_for(
        &self,
        channel_type: &str,
        conversation_id: &str,
    ) -> crate::Result<Option<ChannelMessageRecord>> {
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, channel_type, conversation_id, external_message_id,
                   timestamp, direction, sender, content, session_id, created_at
            FROM channel_messages
            WHERE CAST(org_id AS TEXT) = ? AND channel_type = ? AND conversation_id = ?
            ORDER BY timestamp DESC, id DESC
            LIMIT 1
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(self.tenant.org_id().as_str())
            .bind(channel_type)
            .bind(conversation_id)
            .fetch_optional(tx.as_mut())
            .await?;

        let record = row.map(|row| Self::map_row(&row)).transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<ChannelMessageRecord> {
        let direction_str: String = row.try_get("direction")?;
        Ok(ChannelMessageRecord {
            id: row.try_get("id")?,
            channel_type: row.try_get("channel_type")?,
            conversation_id: row.try_get("conversation_id")?,
            external_message_id: row.try_get("external_message_id")?,
            timestamp: row.try_get("timestamp")?,
            direction: ChannelMessageDirection::from_str(&direction_str)?,
            sender: row.try_get("sender")?,
            content: row.try_get("content")?,
            session_id: row.try_get("session_id")?,
            created_at: row.try_get("created_at")?,
        })
    }
}

/// `RAR4`: the session row's durable account affinity and the live
/// per-account session counts that feed launch-time account selection.
#[cfg(test)]
mod session_account_affinity_tests {
    use super::*;
    use crate::{Database, TenantContext};
    use ah_credentials::account_limits::WindowKind;
    use ah_credentials::{
        Account, AgentSoftware, InMemoryLimitSnapshots, RateLimitInfo, RotationState,
        candidates_with_live_counts, select_assignments,
    };
    use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
    use chrono::{Duration, Utc};

    /// A Claude account; `fresh_quota` gives it a nearly untouched weekly
    /// window that resets soon, which the scored policy strongly prefers when
    /// load is equal. The window is seeded into `limits` as the weekly and
    /// rolling 5-hour windows (one merged snapshot fed both before the account
    /// limits store, AL9).
    fn claude_account(
        name: &str,
        fresh_quota: bool,
        limits: &mut InMemoryLimitSnapshots,
    ) -> Account {
        let account = Account::new(name.to_string(), AgentSoftware::Claude);
        if fresh_quota {
            let reading = RateLimitInfo {
                requests_used: Some(10),
                requests_limit: Some(100),
                requests_remaining: Some(90),
                reset_at: Some(Utc::now() + Duration::hours(1)),
                window_seconds: Some(7 * 24 * 60 * 60),
                observed_at: Utc::now(),
                usage_percent: Some(10),
                available_resets: 0,
                reset_expiries: Vec::new(),
            };
            for kind in [WindowKind::Weekly, WindowKind::Rolling5h] {
                limits.insert(account.agent, name, kind, "", reading.clone());
            }
        }
        account
    }

    fn select_one(
        accounts: &[Account],
        live: &HashMap<String, u32>,
        limits: &InMemoryLimitSnapshots,
    ) -> String {
        let candidates = candidates_with_live_counts(accounts, live, limits);
        let picked = select_assignments(
            &candidates,
            1,
            &ah_credentials::PolicyWeights::default(),
            &RotationState::default(),
            &AgentSoftware::Claude,
            Utc::now(),
        );
        picked.first().expect("an eligible account").account_name.clone()
    }

    #[tokio::test]
    async fn test_session_record_persists_associated_account_and_computes_concurrent_sessions() {
        let db = Database::open_in_memory().await.expect("open sqlite");
        // The daemon readiness probe prepares the list statements, which now
        // name every affinity column.
        SessionStore::validate_list_schema(db.pool()).await.expect("list schema");
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);

        // --- Persistence across create / update / list --------------------
        let mut bound = SessionRecord::new("bound-session", "running", "2026-10-16T08:00:00Z");
        let mut affinity = SessionAccountAffinity {
            effective_allowed_providers: Some(vec!["anthropic".to_string()]),
            effective_allowed_accounts: Some(vec![
                "corp-account-1".to_string(),
                "corp-account-2".to_string(),
            ]),
            history_exposed_repositories: vec!["repo-company-a".to_string()],
            ..Default::default()
        };
        affinity.bind(
            "corp-account-1",
            Some("anthropic".to_string()),
            AccountLineageReason::Initial,
            1_000,
        );
        bound.set_account_affinity(affinity.clone());
        store.insert(&bound).await.expect("insert");

        let read = store.get("bound-session").await.unwrap().expect("row");
        assert_eq!(read.associated_account.as_deref(), Some("corp-account-1"));
        assert_eq!(read.associated_provider.as_deref(), Some("anthropic"));
        assert_eq!(read.account_lineage, affinity.account_lineage);
        assert_eq!(
            read.effective_allowed_providers,
            Some(vec!["anthropic".to_string()])
        );
        assert_eq!(
            read.effective_allowed_accounts,
            Some(vec![
                "corp-account-1".to_string(),
                "corp-account-2".to_string()
            ])
        );
        assert_eq!(
            read.history_exposed_repositories,
            vec!["repo-company-a".to_string()]
        );

        // A full-row update (a lifecycle write of a row read earlier) keeps
        // the affinity, and an atomic switch extends the lineage.
        let mut lifecycle = read.clone();
        lifecycle.status = "paused".to_string();
        store.update(&lifecycle).await.expect("update");
        let previous = store
            .record_account_switch(
                "bound-session",
                "corp-account-2",
                Some("anthropic"),
                AccountLineageReason::RateLimit,
                2_000,
            )
            .await
            .expect("switch");
        assert_eq!(previous.as_deref(), Some("corp-account-1"));
        // A projection that knows no account (the REST layer's upsert) must
        // not erase the binding.
        let mut projection = SessionRecord::new("bound-session", "paused", "2026-10-16T08:00:00Z");
        projection.workspace_path = Some("/work".to_string());
        store.insert(&projection).await.expect("account-less upsert");

        let listed = store.list().await.expect("list");
        let listed = listed.iter().find(|r| r.id == "bound-session").expect("listed");
        assert_eq!(listed.associated_account.as_deref(), Some("corp-account-2"));
        assert_eq!(listed.workspace_path.as_deref(), Some("/work"));
        assert_eq!(listed.account_lineage.len(), 2);
        assert_eq!(
            listed.account_lineage[1].reason,
            AccountLineageReason::RateLimit
        );
        assert_eq!(
            listed.history_exposed_repositories,
            vec!["repo-company-a".to_string()]
        );
        let by_status = store.list_by_status("paused").await.expect("list by status");
        assert_eq!(
            by_status[0].effective_allowed_accounts,
            listed.effective_allowed_accounts
        );
        let page = store
            .list_filtered_prefix(&SessionListFilter::default(), Some(10))
            .await
            .expect("prefix");
        assert_eq!(
            page.records[0].associated_account.as_deref(),
            Some("corp-account-2")
        );

        // --- Live per-account counts feed selection ----------------------
        // Three Live sessions on corp-account-1, none on corp-account-2.
        for index in 0..3 {
            let mut live = SessionRecord::new(
                format!("live-{index}"),
                "running",
                format!("2026-10-16T09:0{index}:00Z"),
            );
            let mut affinity = SessionAccountAffinity::default();
            affinity.bind("corp-account-1", None, AccountLineageReason::Initial, 3_000);
            live.set_account_affinity(affinity);
            store.insert(&live).await.expect("insert live session");
        }
        let counts = store.live_account_session_counts().await.expect("live counts");
        assert_eq!(counts.get("corp-account-1"), Some(&3));
        // corp-account-2's only session ("bound-session") is parked (Dormant),
        // so it holds no live slot.
        assert_eq!(counts.get("corp-account-2"), None);

        let mut limits = InMemoryLimitSnapshots::new();
        let accounts = vec![
            claude_account("corp-account-1", true, &mut limits),
            claude_account("corp-account-2", false, &mut limits),
        ];
        // Non-vacuity: with no load corp-account-1's fresh quota wins ...
        assert_eq!(
            select_one(&accounts, &HashMap::new(), &limits),
            "corp-account-1"
        );
        // ... the real live counts from SQLite make corp-account-2 win.
        assert_eq!(select_one(&accounts, &counts, &limits), "corp-account-2");

        // Negative control: once the three sessions complete, corp-account-1
        // holds no live session and wins again.
        for index in 0..3 {
            store
                .update_status(
                    &format!("live-{index}"),
                    "completed",
                    Some("2026-10-16T10:00:00Z"),
                )
                .await
                .expect("complete");
        }
        let drained = store.live_account_session_counts().await.expect("live counts");
        assert_eq!(drained.get("corp-account-1").copied().unwrap_or(0), 0);
        assert_eq!(select_one(&accounts, &drained, &limits), "corp-account-1");
    }
}

/// Session priority persistence (`specs/Inbox-Prioritization.md`, Session
/// Priority → Lifecycle: "Priority is stored on the session record and
/// survives daemon restarts and session resumes").
#[cfg(test)]
mod session_priority_tests {
    use super::*;
    use crate::migrations::{SQLITE_MIGRATOR, run_sqlite_migrations};
    use crate::{Database, PoolConfig, TenantContext};
    use ah_domain_types::SessionPriority;
    use sqlx::migrate::Migrator;
    use sqlx::{ConnectOptions, Connection};
    use std::borrow::Cow;

    /// The migration that added `sessions.priority`.
    const PRIORITY_MIGRATION_VERSION: i64 = 20261023000200;

    fn record(id: &str, priority: SessionPriority) -> SessionRecord {
        let mut record = SessionRecord::new(id, "running", "2026-10-14T09:00:00Z");
        record.priority = priority;
        record
    }

    async fn priority_of(store: &SessionStore, id: &str) -> SessionPriority {
        store.get(id).await.expect("read session").expect("session row exists").priority
    }

    /// Priority written on create and on update reads back; a row inserted
    /// with the pre-migration schema and then migrated reads as `normal`.
    /// Negative control: updating another column of the session leaves its
    /// priority unchanged.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#lifecycle
    #[tokio::test]
    async fn test_session_priority_round_trips_through_local_db() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let tenant = TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);

        // Written on create: every level survives the round trip, so the
        // column is not silently collapsing to its default.
        for (index, level) in SessionPriority::ALL.into_iter().enumerate() {
            let id = format!("created-{index}");
            store.insert(&record(&id, level)).await.expect("insert session");
            assert_eq!(priority_of(&store, &id).await, level, "create {level}");
        }

        // Written on update.
        let mut session = store.get("created-0").await.expect("read").expect("row");
        assert_eq!(session.priority, SessionPriority::Urgent);
        session.priority = SessionPriority::Low;
        store.update(&session).await.expect("update priority");
        assert_eq!(priority_of(&store, "created-0").await, SessionPriority::Low);

        // Negative control: a status-only update and a full-row update that
        // changes other columns leave the priority as it was.
        store
            .update_status("created-0", "completed", Some("2026-10-14T10:00:00Z"))
            .await
            .expect("update status");
        assert_eq!(priority_of(&store, "created-0").await, SessionPriority::Low);
        let mut session = store.get("created-0").await.expect("read").expect("row");
        assert_eq!(
            session.status, "completed",
            "vacuity: the status update landed"
        );
        session.workspace_path = Some("/work/elsewhere".to_string());
        session.role = Some("reviewer".to_string());
        store.update(&session).await.expect("update other columns");
        let reread = store.get("created-0").await.expect("read").expect("row");
        assert_eq!(reread.workspace_path.as_deref(), Some("/work/elsewhere"));
        assert_eq!(reread.priority, SessionPriority::Low);
        // And the neighbouring rows were not touched by either update.
        assert_eq!(
            priority_of(&store, "created-1").await,
            SessionPriority::High
        );

        // The CHECK constraint keeps a level the domain does not know out of
        // the table.
        let refused = sqlx::query(
            "INSERT INTO sessions (id, status, started_at, priority) \
             VALUES ('bad', 'running', '2026-10-14T09:00:00Z', 'critical')",
        )
        .execute(db.pool())
        .await;
        assert!(
            refused.is_err(),
            "an unknown level must be refused by the schema"
        );

        // Pre-migration row: apply every migration before the priority one,
        // insert a session the way an older binary did, then open the file
        // with the current binary, which applies the rest.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pre-priority.sqlite");
        let before = Migrator {
            migrations: Cow::Owned(
                SQLITE_MIGRATOR
                    .iter()
                    .filter(|migration| migration.version < PRIORITY_MIGRATION_VERSION)
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        };
        let mut connection = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .connect()
            .await
            .expect("open sqlite file");
        run_sqlite_migrations(&mut connection, &before)
            .await
            .expect("apply the migrations before the priority column");
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('sessions')")
                .fetch_all(&mut connection)
                .await
                .expect("read sessions columns");
        assert!(
            !columns.iter().any(|column| column == "priority"),
            "vacuity: the pre-migration schema has no priority column: {columns:?}"
        );
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at) \
             VALUES ('legacy', 'completed', '2026-10-01T00:00:00Z')",
        )
        .execute(&mut connection)
        .await
        .expect("insert a pre-migration session");
        connection.close().await.expect("close");

        let upgraded = Database::open_sqlite_path(&path, &PoolConfig::default())
            .await
            .expect("open and migrate the pre-priority database");
        let store = SessionStore::new(upgraded.pool(), &tenant);
        let legacy = store.get("legacy").await.expect("read").expect("legacy row survives");
        assert_eq!(
            legacy.status, "completed",
            "vacuity: it is the row inserted above"
        );
        assert_eq!(legacy.priority, SessionPriority::Normal);
    }
}

/// HHP-M2 L3: the session listing is served by the tenant indexes.
#[cfg(test)]
mod session_list_index_tests {
    use super::*;

    const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
    const ORG_B: &str = "22222222-2222-4222-8222-222222222222";
    const TEAM: &str = "33333333-3333-4333-8333-333333333333";

    /// The count and the page of a listing's scope, with and without a team.
    fn listing_statements(postgres: bool) -> Vec<(String, bool)> {
        let team = crate::tenant::TeamId::new(TEAM).unwrap();
        let mut statements = Vec::new();
        for team in [None, Some(&team)] {
            let mut count = "SELECT COUNT(*) FROM sessions WHERE ".to_string();
            push_session_list_scope(&mut count, team, postgres);
            let mut rows = "SELECT id FROM sessions WHERE ".to_string();
            push_session_list_scope(&mut rows, team, postgres);
            rows.push_str(" ORDER BY started_at DESC, id DESC LIMIT 200");
            statements.push((count, team.is_some()));
            statements.push((rows, team.is_some()));
        }
        statements
    }

    /// SQLite: the count and the page search an index by the organization
    /// (`idx_sessions_tenant*`, or `idx_sessions_team` with a team) and scan
    /// no table; the listing is the tenant's alone.
    #[tokio::test]
    async fn the_sqlite_session_list_is_served_by_a_tenant_index() {
        let db = crate::Database::open_in_memory().await.expect("database");
        let pool = db.pool();
        for (sql, with_team) in listing_statements(false) {
            let explain = format!("EXPLAIN QUERY PLAN {sql}");
            let mut query = sqlx::query(&explain).bind(ORG_A);
            if with_team {
                query = query.bind(TEAM);
            }
            let plan = query
                .fetch_all(pool)
                .await
                .expect("a query plan")
                .iter()
                .map(|row| row.try_get::<String, _>("detail").expect("detail"))
                .collect::<Vec<_>>();
            assert!(
                plan.iter().any(|step| step.starts_with("SEARCH sessions USING")
                    && step.contains("INDEX idx_sessions_")
                    && step.contains("(org_id=?")),
                "{sql}\nis not served by an index on org_id: {plan:?}"
            );
            assert!(
                !plan.iter().any(|step| step.starts_with("SCAN sessions")),
                "{sql}\nscans the sessions table: {plan:?}"
            );
        }

        for (id, org) in [("s-a1", ORG_A), ("s-a2", ORG_A), ("s-b1", ORG_B)] {
            crate::models::test_insert_minimal_session_row(pool, id, org)
                .await
                .expect("row");
        }
        let tenant =
            crate::tenant::TenantContext::new(crate::tenant::TenantId::new(ORG_A).unwrap());
        let page = SessionStore::new(pool, &tenant)
            .list_filtered_prefix(&SessionListFilter::default(), Some(10))
            .await
            .expect("a page");
        let mut ids = page.records.iter().map(|record| record.id.as_str()).collect::<Vec<_>>();
        ids.sort_unstable();
        assert_eq!(
            (ids, page.total),
            (vec!["s-a1", "s-a2"], 2),
            "org A's sessions alone"
        );
    }

    /// PostgreSQL (the migrated database `just test-rust-package` provides):
    /// with sequential scans disabled, so that the plan shows whether an
    /// index CAN serve the statement whatever the table's size, the count
    /// and the page search an index by `org_id` (an `Index Cond`); the old
    /// scope, `CAST(org_id AS TEXT) = ?`, could not.
    #[tokio::test]
    async fn the_postgres_session_list_is_served_by_a_tenant_index() {
        let url = std::env::var("DATABASE_URL")
            .expect("just test-rust-package must provide an ephemeral PostgreSQL DATABASE_URL");
        assert!(
            url.starts_with("postgres://") || url.starts_with("postgresql://"),
            "package test DATABASE_URL must target PostgreSQL"
        );
        let db =
            crate::Database::open_postgres(&url, &crate::connection::PostgresConfig::default())
                .await
                .unwrap_or_else(|error| panic!("open migrated PostgreSQL database: {error}"));
        let plan_of = |sql: String, binds: Vec<String>, limit: Option<i64>| {
            let pool = db.pool().clone();
            async move {
                let mut tx = pool.begin().await.expect("tx");
                sqlx::query("SET LOCAL enable_seqscan = off")
                    .execute(&mut *tx)
                    .await
                    .expect("disable seqscan");
                let explain = crate::dialect::to_pg_placeholders(&format!("EXPLAIN {sql}"));
                let mut query = sqlx::query(&explain);
                for value in &binds {
                    query = query.bind(value.as_str());
                }
                if let Some(limit) = limit {
                    query = query.bind(limit);
                }
                let plan = query
                    .fetch_all(&mut *tx)
                    .await
                    .expect("a query plan")
                    .iter()
                    .map(|row| row.try_get::<String, _>(0).expect("plan line"))
                    .collect::<Vec<_>>()
                    .join("\n");
                tx.rollback().await.expect("rollback");
                plan
            }
        };
        for (sql, with_team) in listing_statements(true) {
            let mut binds = vec![ORG_A.to_string()];
            if with_team {
                binds.push(TEAM.to_string());
            }
            let plan = plan_of(sql.clone(), binds, None).await;
            // An index search: an index condition on the organization, not a
            // whole-index scan that filters every entry.
            assert!(
                plan.contains("Index Cond") && plan.contains("org_id"),
                "{sql}\nis not an index search on PostgreSQL:\n{plan}"
            );
        }
        // A keyset page (`filter.after`, as `list_filtered_prefix` writes
        // and binds it): its `started_at` bound is part of the index search
        // under the uuid scope, not a filter over the organization's rows.
        let after = SessionListFilter {
            after: Some(SessionListKey {
                started_at: "2026-11-01T00:00:00.000Z".to_string(),
                id: "s-0500".to_string(),
            }),
            ..SessionListFilter::default()
        };
        let keyset = session_list_rows_sql(None, &after, true, true);
        let binds = vec![
            ORG_A.to_string(),
            "2026-11-01T00:00:00.000Z".to_string(),
            "2026-11-01T00:00:00.000Z".to_string(),
            "s-0500".to_string(),
        ];
        let plan = plan_of(keyset.clone(), binds, Some(50)).await;
        let conditions = plan
            .lines()
            .filter(|line| line.contains("Index Cond"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            conditions.contains("org_id") && conditions.contains("started_at"),
            "{keyset}\nkeyset page: org_id and started_at are not both index conditions:\n{plan}"
        );
        // The measurement this guards: the old scope is no index search
        // (a whole-table, or at best whole-index, scan).
        let old = "SELECT COUNT(*) FROM sessions WHERE CAST(org_id AS TEXT) = ?".to_string();
        let plan = plan_of(old, vec![ORG_A.to_string()], None).await;
        assert!(
            !plan.contains("Index Cond"),
            "the old scope was expected to search no index:\n{plan}"
        );
    }
}
