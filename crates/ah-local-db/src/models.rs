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

use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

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
pub struct TaskStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> TaskStore<'a> {
    /// Create a new TaskStore with the given database connection.
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    /// Create a new task and return the created record.
    pub fn create(&self, params: &CreateTaskParams) -> crate::Result<TaskRecord> {
        let id = params.id.clone().unwrap_or_default();
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        self.conn.execute(
            r#"
            INSERT INTO tasks (id, prompt, workspace_path, status, created_at, updated_at)
            VALUES (?, ?, ?, 'pending', ?, ?)
            "#,
            params![id.0, params.prompt, params.workspace_path, now, now],
        )?;

        self.get(&id)?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve created task"))
    }

    /// Get a task by its ID.
    pub fn get(&self, id: &TaskId) -> crate::Result<Option<TaskRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, prompt, workspace_path, status, created_at, updated_at
            FROM tasks WHERE id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![id.0], Self::map_row)?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// Update a task with the given parameters.
    pub fn update(&self, id: &TaskId, params: &UpdateTaskParams) -> crate::Result<TaskRecord> {
        let current = self
            .get(id)?
            .ok_or_else(|| crate::Error::generic(format!("Task {} not found", id)))?;

        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let status = params.status.as_ref().unwrap_or(&current.status);
        let workspace_path = params.workspace_path.as_ref().or(current.workspace_path.as_ref());

        self.conn.execute(
            r#"
            UPDATE tasks
            SET status = ?, workspace_path = ?, updated_at = ?
            WHERE id = ?
            "#,
            params![status, workspace_path, now, id.0],
        )?;

        self.get(id)?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve updated task"))
    }

    /// List tasks with optional filtering.
    pub fn list(&self, filter: &TaskFilter) -> crate::Result<Vec<TaskRecord>> {
        let mut sql = String::from(
            "SELECT id, prompt, workspace_path, status, created_at, updated_at \
             FROM tasks WHERE 1=1",
        );
        let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(ref status) = filter.status {
            sql.push_str(" AND status = ?");
            param_values.push(Box::new(status.clone()));
        }

        if let Some(ref prefix) = filter.workspace_path_prefix {
            sql.push_str(" AND workspace_path LIKE ?");
            param_values.push(Box::new(format!("{}%", prefix)));
        }

        sql.push_str(" ORDER BY created_at DESC");

        if let Some(limit) = filter.limit {
            sql.push_str(&format!(" LIMIT {}", limit));
        }

        if let Some(offset) = filter.offset {
            sql.push_str(&format!(" OFFSET {}", offset));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> =
            param_values.iter().map(|p| p.as_ref()).collect();

        let records = stmt.query_map(param_refs.as_slice(), Self::map_row)?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Delete a task by its ID.
    pub fn delete(&self, id: &TaskId) -> crate::Result<()> {
        self.conn.execute("DELETE FROM tasks WHERE id = ?", params![id.0])?;
        Ok(())
    }

    /// Get all sessions belonging to a task.
    pub fn get_sessions(&self, task_id: &TaskId) -> crate::Result<Vec<SessionRecord>> {
        let session_store = SessionStore::new(self.conn);
        session_store.list_by_task(task_id)
    }

    /// Helper function to map a database row to a TaskRecord.
    fn map_row(row: &rusqlite::Row) -> rusqlite::Result<TaskRecord> {
        Ok(TaskRecord {
            id: TaskId(row.get(0)?),
            prompt: row.get(1)?,
            workspace_path: row.get(2)?,
            status: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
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

pub struct DraftRecord {
    pub id: String,
    pub description: String,
    pub repository: String,
    pub branch: Option<String>,
    pub models: String, // JSON string
    pub created_at: String,
    pub updated_at: String,
}

/// Database operations for repositories.
pub struct RepoStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> RepoStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, record: &RepoRecord) -> crate::Result<i64> {
        self.conn.execute(
            r#"
            INSERT INTO repos (vcs, root_path, remote_url, default_branch, created_at)
            VALUES (?, ?, ?, ?, ?)
            "#,
            params![
                record.vcs,
                record.root_path,
                record.remote_url,
                record.default_branch,
                record.created_at
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn get_by_root_path(&self, root_path: &str) -> crate::Result<Option<RepoRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, vcs, root_path, remote_url, default_branch, created_at
            FROM repos WHERE root_path = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![root_path], |row| {
            Ok(RepoRecord {
                id: row.get(0)?,
                vcs: row.get(1)?,
                root_path: row.get(2)?,
                remote_url: row.get(3)?,
                default_branch: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    pub fn list(&self) -> crate::Result<Vec<RepoRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, vcs, root_path, remote_url, default_branch, created_at
            FROM repos ORDER BY created_at DESC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(RepoRecord {
                id: row.get(0)?,
                vcs: row.get(1)?,
                root_path: row.get(2)?,
                remote_url: row.get(3)?,
                default_branch: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;

        let mut repos = Vec::new();
        for row in rows {
            repos.push(row?);
        }
        Ok(repos)
    }

    pub fn get_by_id(&self, id: i64) -> crate::Result<Option<RepoRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, vcs, root_path, remote_url, default_branch, created_at
            FROM repos WHERE id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![id], |row| {
            Ok(RepoRecord {
                id: row.get(0)?,
                vcs: row.get(1)?,
                root_path: row.get(2)?,
                remote_url: row.get(3)?,
                default_branch: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }
}

/// Database operations for agents.
pub struct AgentStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> AgentStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, record: &AgentRecord) -> crate::Result<i64> {
        self.conn.execute(
            r#"
            INSERT INTO agents (name, version, metadata)
            VALUES (?, ?, ?)
            "#,
            params![record.name, record.version, record.metadata],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn get_by_name_version(
        &self,
        name: &str,
        version: &str,
    ) -> crate::Result<Option<AgentRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, name, version, metadata
            FROM agents WHERE name = ? AND version = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![name, version], |row| {
            Ok(AgentRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                version: row.get(2)?,
                metadata: row.get(3)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }
}

/// Database operations for runtimes.
pub struct RuntimeStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> RuntimeStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, record: &RuntimeRecord) -> crate::Result<i64> {
        self.conn.execute(
            r#"
            INSERT INTO runtimes (type, devcontainer_path, metadata)
            VALUES (?, ?, ?)
            "#,
            params![record.type_, record.devcontainer_path, record.metadata],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn get_or_insert_local(&self) -> crate::Result<i64> {
        // Try to find existing local runtime
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id FROM runtimes WHERE type = 'local'
            "#,
        )?;

        let mut rows = stmt.query_map(params![], |row| row.get::<_, i64>(0))?;

        if let Some(Ok(id)) = rows.next() {
            return Ok(id);
        }

        // Insert new local runtime
        self.conn.execute(
            r#"
            INSERT INTO runtimes (type, devcontainer_path, metadata)
            VALUES ('local', NULL, NULL)
            "#,
            params![],
        )?;
        Ok(self.conn.last_insert_rowid())
    }
}

/// Database operations for sessions.
pub struct SessionStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> SessionStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    /// Insert a new session record.
    pub fn insert(&self, record: &SessionRecord) -> crate::Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO sessions (
                id, task_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                log_path, workspace_path, started_at, ended_at, agent_config, runtime_config
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
            params![
                record.id,
                record.task_id,
                record.repo_id,
                record.workspace_id,
                record.agent_id,
                record.runtime_id,
                record.multiplexer_kind,
                record.mux_session,
                record.mux_window,
                record.pane_left,
                record.pane_right,
                record.pid_agent,
                record.status,
                record.log_path,
                record.workspace_path,
                record.started_at,
                record.ended_at,
                record.agent_config,
                record.runtime_config
            ],
        )?;
        Ok(())
    }

    /// Get a session by its ID.
    pub fn get(&self, session_id: &str) -> crate::Result<Option<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, task_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config
            FROM sessions WHERE id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![session_id], Self::map_row)?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// List sessions belonging to a task.
    pub fn list_by_task(&self, task_id: &TaskId) -> crate::Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, task_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config
            FROM sessions WHERE task_id = ?
            ORDER BY started_at ASC
            "#,
        )?;

        let records = stmt.query_map(params![task_id.0], Self::map_row)?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Helper function to map a database row to a SessionRecord.
    fn map_row(row: &rusqlite::Row) -> rusqlite::Result<SessionRecord> {
        Ok(SessionRecord {
            id: row.get(0)?,
            task_id: row.get(1)?,
            repo_id: row.get(2)?,
            workspace_id: row.get(3)?,
            agent_id: row.get(4)?,
            runtime_id: row.get(5)?,
            multiplexer_kind: row.get(6)?,
            mux_session: row.get(7)?,
            mux_window: row.get(8)?,
            pane_left: row.get(9)?,
            pane_right: row.get(10)?,
            pid_agent: row.get(11)?,
            status: row.get(12)?,
            log_path: row.get(13)?,
            workspace_path: row.get(14)?,
            started_at: row.get(15)?,
            ended_at: row.get(16)?,
            agent_config: row.get(17)?,
            runtime_config: row.get(18)?,
        })
    }

    pub fn update_status(
        &self,
        session_id: &str,
        status: &str,
        ended_at: Option<&str>,
    ) -> crate::Result<()> {
        self.conn.execute(
            r#"
            UPDATE sessions
            SET status = ?, ended_at = ?
            WHERE id = ?
            "#,
            params![status, ended_at, session_id],
        )?;
        Ok(())
    }

    /// Update a session record with all fields.
    pub fn update(&self, record: &SessionRecord) -> crate::Result<()> {
        self.conn.execute(
            r#"
            UPDATE sessions
            SET task_id = ?, repo_id = ?, workspace_id = ?, agent_id = ?, runtime_id = ?,
                multiplexer_kind = ?, mux_session = ?, mux_window = ?, pane_left = ?,
                pane_right = ?, pid_agent = ?, status = ?, log_path = ?, workspace_path = ?,
                started_at = ?, ended_at = ?, agent_config = ?, runtime_config = ?
            WHERE id = ?
            "#,
            params![
                record.task_id,
                record.repo_id,
                record.workspace_id,
                record.agent_id,
                record.runtime_id,
                record.multiplexer_kind,
                record.mux_session,
                record.mux_window,
                record.pane_left,
                record.pane_right,
                record.pid_agent,
                record.status,
                record.log_path,
                record.workspace_path,
                record.started_at,
                record.ended_at,
                record.agent_config,
                record.runtime_config,
                record.id
            ],
        )?;
        Ok(())
    }

    pub fn delete(&self, session_id: &str) -> crate::Result<()> {
        self.conn.execute("DELETE FROM sessions WHERE id = ?", params![session_id])?;
        Ok(())
    }

    /// List all sessions ordered by start time (newest first).
    pub fn list(&self) -> crate::Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, task_id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config
            FROM sessions
            ORDER BY started_at DESC
            "#,
        )?;

        let records = stmt.query_map([], Self::map_row)?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }
}

/// Database operations for task launch parameters (legacy).
pub struct TaskLaunchParamsStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> TaskLaunchParamsStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, record: &TaskLaunchParamsRecord) -> crate::Result<i64> {
        self.conn.execute(
            r#"
            INSERT INTO task_launch_params (session_id, prompt, repo_url, branch, "commit", delivery, instances, labels, browser_automation, browser_profile, chatgpt_username, codex_workspace)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
            params![
                record.session_id,
                record.prompt,
                record.repo_url,
                record.branch,
                record.commit,
                record.delivery,
                record.instances,
                record.labels,
                record.browser_automation,
                record.browser_profile,
                record.chatgpt_username,
                record.codex_workspace
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn get_by_session(
        &self,
        session_id: &str,
    ) -> crate::Result<Option<TaskLaunchParamsRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, session_id, prompt, repo_url, branch, "commit", delivery, instances, labels, browser_automation, browser_profile, chatgpt_username, codex_workspace
            FROM task_launch_params WHERE session_id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![session_id], |row| {
            Ok(TaskLaunchParamsRecord {
                id: row.get(0)?,
                session_id: row.get(1)?,
                prompt: row.get(2)?,
                repo_url: row.get(3)?,
                branch: row.get(4)?,
                commit: row.get(5)?,
                delivery: row.get(6)?,
                instances: row.get(7)?,
                labels: row.get(8)?,
                browser_automation: row.get(9)?,
                browser_profile: row.get(10)?,
                chatgpt_username: row.get(11)?,
                codex_workspace: row.get(12)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }
}

/// Database operations for filesystem snapshots.
pub struct FsSnapshotStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> FsSnapshotStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, record: &FsSnapshotRecord) -> crate::Result<i64> {
        self.conn.execute(
            r#"
            INSERT INTO fs_snapshots (session_id, ts, provider, ref, path, parent_id, metadata)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
            params![
                record.session_id,
                record.ts,
                record.provider,
                record.ref_,
                record.path,
                record.parent_id,
                record.metadata
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_by_session(&self, session_id: &str) -> crate::Result<Vec<FsSnapshotRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, session_id, ts, provider, ref, path, parent_id, metadata
            FROM fs_snapshots
            WHERE session_id = ?
            ORDER BY ts ASC
            "#,
        )?;

        let records = stmt.query_map(params![session_id], |row| {
            Ok(FsSnapshotRecord {
                id: row.get(0)?,
                session_id: row.get(1)?,
                ts: row.get(2)?,
                provider: row.get(3)?,
                ref_: row.get(4)?,
                path: row.get(5)?,
                parent_id: row.get(6)?,
                metadata: row.get(7)?,
            })
        })?;

        let mut snapshots = Vec::new();
        for record in records {
            snapshots.push(record?);
        }
        Ok(snapshots)
    }
}

/// Database operations for key-value store.
pub struct KvStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> KvStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn set(&self, scope: &str, key: &str, value: Option<&str>) -> crate::Result<()> {
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO kv (scope, k, v)
            VALUES (?, ?, ?)
            "#,
            params![scope, key, value],
        )?;
        Ok(())
    }

    pub fn get(&self, scope: &str, key: &str) -> crate::Result<Option<String>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT v FROM kv WHERE scope = ? AND k = ?
            "#,
        )?;

        let mut rows =
            stmt.query_map(params![scope, key], |row| row.get::<_, Option<String>>(0))?;

        match rows.next() {
            Some(Ok(Some(value))) => Ok(Some(value)),
            Some(Ok(None)) => Ok(None),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }
}

/// Database operations for drafts.
pub struct DraftStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> DraftStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, record: &DraftRecord) -> crate::Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO drafts (id, description, repository, branch, models, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
            params![
                record.id,
                record.description,
                record.repository,
                record.branch,
                record.models,
                record.created_at,
                record.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn get_by_id(&self, id: &str) -> crate::Result<Option<DraftRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, description, repository, branch, models, created_at, updated_at
            FROM drafts WHERE id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![id], |row| {
            Ok(DraftRecord {
                id: row.get(0)?,
                description: row.get(1)?,
                repository: row.get(2)?,
                branch: row.get(3)?,
                models: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    pub fn list(&self) -> crate::Result<Vec<DraftRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, description, repository, branch, models, created_at, updated_at
            FROM drafts ORDER BY updated_at DESC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(DraftRecord {
                id: row.get(0)?,
                description: row.get(1)?,
                repository: row.get(2)?,
                branch: row.get(3)?,
                models: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })?;

        let mut drafts = Vec::new();
        for row in rows {
            drafts.push(row?);
        }
        Ok(drafts)
    }

    pub fn update(&self, record: &DraftRecord) -> crate::Result<()> {
        self.conn.execute(
            r#"
            UPDATE drafts SET description = ?, repository = ?, branch = ?, models = ?, updated_at = ?
            WHERE id = ?
            "#,
            params![
                record.description,
                record.repository,
                record.branch,
                record.models,
                record.updated_at,
                record.id
            ],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> crate::Result<()> {
        self.conn.execute("DELETE FROM drafts WHERE id = ?", params![id])?;
        Ok(())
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
}

impl std::fmt::Display for FeedbackType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeedbackType::Question => write!(f, "question"),
            FeedbackType::Options => write!(f, "options"),
            FeedbackType::Confirmation => write!(f, "confirmation"),
            FeedbackType::Information => write!(f, "information"),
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
    /// Path to directory containing HTML content (relative to .ah/feedback/)
    pub content_dir: Option<String>,
    /// Current status of this feedback request
    pub status: FeedbackStatus,
    /// User's response (JSON value)
    pub response: Option<serde_json::Value>,
    /// Timestamp when this request was created (ISO 8601 format)
    pub created_at: String,
    /// Timestamp when this request was last updated (ISO 8601 format)
    pub updated_at: String,
    /// Optional expiration timestamp (ISO 8601 format)
    pub expires_at: Option<String>,
}

impl FeedbackRequestRecord {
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
    /// Path to directory containing HTML content
    pub content_dir: Option<String>,
    /// Optional expiration timestamp
    pub expires_at: Option<String>,
}

/// Parameters for updating a feedback request.
#[derive(Debug, Clone, Default)]
pub struct UpdateFeedbackRequestParams {
    /// New status
    pub status: Option<FeedbackStatus>,
    /// User's response
    pub response: Option<serde_json::Value>,
}

/// Filter options for listing feedback requests.
#[derive(Debug, Clone, Default)]
pub struct FeedbackRequestFilter {
    /// Filter by task ID
    pub task_id: Option<String>,
    /// Filter by status
    pub status: Option<FeedbackStatus>,
    /// Filter by feedback type
    pub feedback_type: Option<FeedbackType>,
    /// Maximum number of results to return
    pub limit: Option<i64>,
    /// Number of results to skip (for pagination)
    pub offset: Option<i64>,
}

// =============================================================================
// Feedback Request Store
// =============================================================================

/// Database operations for feedback requests.
///
/// Provides CRUD operations and query methods for FeedbackRequestRecord entities.
/// Feedback requests are used for asynchronous human feedback during loop execution.
pub struct FeedbackRequestStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> FeedbackRequestStore<'a> {
    /// Create a new FeedbackRequestStore with the given database connection.
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    /// Create a new feedback request and return the created record.
    pub fn create(
        &self,
        params: &CreateFeedbackRequestParams,
    ) -> crate::Result<FeedbackRequestRecord> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let options_json = params.options.as_ref().map(serde_json::to_string).transpose()?;

        self.conn.execute(
            r#"
            INSERT INTO feedback_requests (
                task_id, feedback_type, question, options,
                content_dir, status, created_at, updated_at, expires_at
            )
            VALUES (?, ?, ?, ?, ?, 'pending', ?, ?, ?)
            "#,
            rusqlite::params![
                params.task_id,
                params.feedback_type.to_string(),
                params.question,
                options_json,
                params.content_dir,
                now,
                now,
                params.expires_at
            ],
        )?;

        let id = FeedbackRequestId(self.conn.last_insert_rowid());
        self.get(id)?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve created feedback request"))
    }

    /// Get a feedback request by its ID.
    pub fn get(&self, id: FeedbackRequestId) -> crate::Result<Option<FeedbackRequestRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, task_id, feedback_type, question, options,
                   content_dir, status, response, created_at, updated_at, expires_at
            FROM feedback_requests WHERE id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(rusqlite::params![id.0], Self::map_row)?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// Update a feedback request with the given parameters.
    ///
    /// Only non-None fields in UpdateFeedbackRequestParams are updated.
    /// The updated_at timestamp is always refreshed.
    pub fn update(
        &self,
        id: FeedbackRequestId,
        params: &UpdateFeedbackRequestParams,
    ) -> crate::Result<FeedbackRequestRecord> {
        // First, fetch the current record to merge with updates
        let current = self
            .get(id)?
            .ok_or_else(|| crate::Error::generic(format!("Feedback request {} not found", id)))?;

        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        let status = params.status.unwrap_or(current.status);
        let response = match &params.response {
            Some(r) => Some(r.clone()),
            None => current.response,
        };
        let response_json = response.as_ref().map(serde_json::to_string).transpose()?;

        self.conn.execute(
            r#"
            UPDATE feedback_requests
            SET status = ?, response = ?, updated_at = ?
            WHERE id = ?
            "#,
            rusqlite::params![status.to_string(), response_json, now, id.0],
        )?;

        self.get(id)?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve updated feedback request"))
    }

    /// List feedback requests for a session.
    /// List feedback requests for a task.
    pub fn list_by_task(&self, task_id: &str) -> crate::Result<Vec<FeedbackRequestRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, task_id, feedback_type, question, options,
                   content_dir, status, response, created_at, updated_at, expires_at
            FROM feedback_requests
            WHERE task_id = ?
            ORDER BY created_at DESC
            "#,
        )?;

        let records = stmt.query_map(rusqlite::params![task_id], Self::map_row)?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// List feedback requests with optional filtering.
    pub fn list(
        &self,
        filter: &FeedbackRequestFilter,
    ) -> crate::Result<Vec<FeedbackRequestRecord>> {
        // Build the query dynamically based on filter options
        let mut sql = String::from(
            "SELECT id, task_id, feedback_type, question, options, \
             content_dir, status, response, created_at, updated_at, expires_at \
             FROM feedback_requests WHERE 1=1",
        );
        let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(ref task_id) = filter.task_id {
            sql.push_str(" AND task_id = ?");
            param_values.push(Box::new(task_id.clone()));
        }

        if let Some(status) = filter.status {
            sql.push_str(" AND status = ?");
            param_values.push(Box::new(status.to_string()));
        }

        if let Some(feedback_type) = filter.feedback_type {
            sql.push_str(" AND feedback_type = ?");
            param_values.push(Box::new(feedback_type.to_string()));
        }

        sql.push_str(" ORDER BY created_at DESC");

        if let Some(limit) = filter.limit {
            sql.push_str(&format!(" LIMIT {}", limit));
        }

        if let Some(offset) = filter.offset {
            sql.push_str(&format!(" OFFSET {}", offset));
        }

        let mut stmt = self.conn.prepare(&sql)?;

        // Convert param_values to references for the query
        let param_refs: Vec<&dyn rusqlite::ToSql> =
            param_values.iter().map(|p| p.as_ref()).collect();

        let records = stmt.query_map(param_refs.as_slice(), Self::map_row)?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Get pending feedback requests for a task.
    pub fn list_pending_by_task(&self, task_id: &str) -> crate::Result<Vec<FeedbackRequestRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, task_id, feedback_type, question, options,
                   content_dir, status, response, created_at, updated_at, expires_at
            FROM feedback_requests
            WHERE task_id = ? AND status = 'pending'
            ORDER BY created_at ASC
            "#,
        )?;

        let records = stmt.query_map(rusqlite::params![task_id], Self::map_row)?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Delete a feedback request by its ID.
    pub fn delete(&self, id: FeedbackRequestId) -> crate::Result<()> {
        self.conn.execute(
            "DELETE FROM feedback_requests WHERE id = ?",
            rusqlite::params![id.0],
        )?;
        Ok(())
    }

    /// Withdraw a feedback request (set status to withdrawn).
    pub fn withdraw(&self, id: FeedbackRequestId) -> crate::Result<FeedbackRequestRecord> {
        self.update(
            id,
            &UpdateFeedbackRequestParams {
                status: Some(FeedbackStatus::Withdrawn),
                ..Default::default()
            },
        )
    }

    /// Submit a response to a feedback request.
    pub fn respond(
        &self,
        id: FeedbackRequestId,
        response: serde_json::Value,
    ) -> crate::Result<FeedbackRequestRecord> {
        // Verify the request is pending
        let request = self
            .get(id)?
            .ok_or_else(|| crate::Error::generic(format!("Feedback request {} not found", id)))?;

        if !request.is_pending() {
            return Err(crate::Error::generic(format!(
                "Cannot respond to feedback request in '{}' status",
                request.status
            )));
        }

        self.update(
            id,
            &UpdateFeedbackRequestParams {
                status: Some(FeedbackStatus::Answered),
                response: Some(response),
            },
        )
    }

    /// Expire feedback requests that have passed their expiration time.
    ///
    /// Returns the number of requests that were expired.
    pub fn expire_overdue(&self) -> crate::Result<usize> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        let count = self.conn.execute(
            r#"
            UPDATE feedback_requests
            SET status = 'expired', updated_at = ?
            WHERE status = 'pending' AND expires_at IS NOT NULL AND expires_at < ?
            "#,
            rusqlite::params![now, now],
        )?;

        Ok(count)
    }

    /// Helper function to map a database row to a FeedbackRequestRecord.
    ///
    /// Expected column order:
    /// id, task_id, feedback_type, question, options, content_dir, status,
    /// response, created_at, updated_at, expires_at
    fn map_row(row: &rusqlite::Row) -> rusqlite::Result<FeedbackRequestRecord> {
        let feedback_type_str: String = row.get(2)?;
        let options_str: Option<String> = row.get(4)?;
        let status_str: String = row.get(6)?;
        let response_str: Option<String> = row.get(7)?;

        Ok(FeedbackRequestRecord {
            id: FeedbackRequestId(row.get(0)?),
            task_id: row.get(1)?,
            feedback_type: FeedbackType::from_str(&feedback_type_str)
                .unwrap_or(FeedbackType::Question),
            question: row.get(3)?,
            options: options_str.and_then(|s| serde_json::from_str(&s).ok()),
            content_dir: row.get(5)?,
            status: FeedbackStatus::from_str(&status_str).unwrap_or(FeedbackStatus::Pending),
            response: response_str.and_then(|s| serde_json::from_str(&s).ok()),
            created_at: row.get(8)?,
            updated_at: row.get(9)?,
            expires_at: row.get(10)?,
        })
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    /// Helper to create an in-memory database for testing.
    fn setup_test_db() -> Database {
        Database::open_in_memory().expect("Failed to create in-memory database")
    }

    /// Helper to create and insert a minimal TaskRecord for testing.
    /// This is needed for tests that create feedback requests with task_id references,
    /// since feedback_requests.task_id has a foreign key constraint to tasks.id.
    fn insert_test_task(conn: &rusqlite::Connection, id: &str) {
        let task_store = super::TaskStore::new(conn);
        task_store
            .create(&CreateTaskParams {
                id: Some(TaskId(id.to_string())),
                prompt: format!("Test prompt for task {}", id),
                workspace_path: Some("/test/workspace".to_string()),
            })
            .expect("Failed to insert test task");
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

    #[test]
    fn test_feedback_request_create_and_get() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create a task first (required for foreign key constraint)
        insert_test_task(&conn, "test-task");

        // Create a feedback request
        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "What is your favorite color?".to_string(),
                options: None,
                content_dir: Some("test/content".to_string()),
                expires_at: None,
            })
            .unwrap();

        assert_eq!(feedback.task_id, "test-task".to_string());
        assert_eq!(feedback.feedback_type, FeedbackType::Question);
        assert_eq!(feedback.question, "What is your favorite color?");
        assert_eq!(feedback.status, FeedbackStatus::Pending);
        assert!(feedback.response.is_none());
        assert_eq!(feedback.content_dir, Some("test/content".to_string()));

        // Get the feedback request by ID
        let retrieved = feedback_store.get(feedback.id).unwrap().unwrap();
        assert_eq!(retrieved.id, feedback.id);
        assert_eq!(retrieved.question, feedback.question);
    }

    #[test]
    fn test_feedback_request_with_options() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create task first (required for foreign key constraint)
        insert_test_task(&conn, "test-task");

        let feedback_store = FeedbackRequestStore::new(&conn);
        let options = serde_json::json!([
            {"id": "a", "label": "Option A"},
            {"id": "b", "label": "Option B"},
            {"id": "c", "label": "Option C"}
        ]);

        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Options,
                question: "Choose an option".to_string(),
                options: Some(options.clone()),
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        assert_eq!(feedback.feedback_type, FeedbackType::Options);
        assert!(feedback.options.is_some());
        assert_eq!(feedback.options.unwrap(), options);
    }

    #[test]
    fn test_feedback_request_respond() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create task first (required for foreign key constraint)
        insert_test_task(&conn, "test-task");

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Confirmation,
                question: "Do you approve?".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        assert!(feedback.is_pending());
        assert!(!feedback.is_terminal());

        // Respond to the feedback
        let response = serde_json::json!(true);
        let updated = feedback_store.respond(feedback.id, response.clone()).unwrap();

        assert_eq!(updated.status, FeedbackStatus::Answered);
        assert!(updated.is_terminal());
        assert!(!updated.is_pending());
        assert_eq!(updated.response, Some(response));
    }

    #[test]
    fn test_feedback_request_cannot_respond_twice() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create task first (required for foreign key constraint)
        insert_test_task(&conn, "test-task");

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Test question".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        // First response succeeds
        feedback_store.respond(feedback.id, serde_json::json!("First answer")).unwrap();

        // Second response should fail
        let result = feedback_store.respond(feedback.id, serde_json::json!("Second answer"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Cannot respond"));
    }

    #[test]
    fn test_feedback_request_withdraw() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create task first (required for foreign key constraint)
        insert_test_task(&conn, "test-task");

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Information,
                question: "FYI: something happened".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        let withdrawn = feedback_store.withdraw(feedback.id).unwrap();
        assert_eq!(withdrawn.status, FeedbackStatus::Withdrawn);
        assert!(withdrawn.is_terminal());
    }

    #[test]
    fn test_feedback_request_list_by_task() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create tasks first (required for foreign key constraint)
        insert_test_task(&conn, "task-1");
        insert_test_task(&conn, "task-2");

        let feedback_store = FeedbackRequestStore::new(&conn);

        // Create feedback for task 1
        feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "task-1".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Task 1 Question 1".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "task-1".to_string(),
                feedback_type: FeedbackType::Confirmation,
                question: "Task 1 Question 2".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        // Create feedback for task 2
        feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "task-2".to_string(),
                feedback_type: FeedbackType::Options,
                question: "Task 2 Question 1".to_string(),
                options: Some(serde_json::json!([{"id": "a", "label": "A"}])),
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        // List feedback for task 1
        let task1_feedback = feedback_store.list_by_task("task-1").unwrap();
        assert_eq!(task1_feedback.len(), 2);

        // List feedback for task 2
        let task2_feedback = feedback_store.list_by_task("task-2").unwrap();
        assert_eq!(task2_feedback.len(), 1);
    }

    #[test]
    fn test_feedback_request_list_pending() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create task first (required for foreign key constraint)
        insert_test_task(&conn, "test-task");

        let feedback_store = FeedbackRequestStore::new(&conn);

        // Create multiple feedback requests
        let fb1 = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Pending question 1".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        let fb2 = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Pending question 2".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Question 3".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        // Respond to fb1 and withdraw fb2
        feedback_store.respond(fb1.id, serde_json::json!("answer")).unwrap();
        feedback_store.withdraw(fb2.id).unwrap();

        // List pending - should only get 1
        let pending = feedback_store.list_pending_by_task("test-task").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].question, "Question 3");
    }

    #[test]
    fn test_feedback_request_filter() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create tasks first (required for foreign key constraint)
        insert_test_task(&conn, "task-1");
        insert_test_task(&conn, "task-2");

        let feedback_store = FeedbackRequestStore::new(&conn);

        // Create various feedback requests
        feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "task-1".to_string(),
                feedback_type: FeedbackType::Question,
                question: "Q1".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        let fb2 = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "task-2".to_string(),
                feedback_type: FeedbackType::Options,
                question: "Q2".to_string(),
                options: Some(serde_json::json!([])),
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        feedback_store.respond(fb2.id, serde_json::json!("a")).unwrap();

        // Filter by task_id
        let filter = FeedbackRequestFilter {
            task_id: Some("task-1".to_string()),
            ..Default::default()
        };
        let results = feedback_store.list(&filter).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].task_id, "task-1".to_string());

        // Filter by status
        let filter = FeedbackRequestFilter {
            status: Some(FeedbackStatus::Answered),
            ..Default::default()
        };
        let results = feedback_store.list(&filter).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].question, "Q2");

        // Filter by feedback_type
        let filter = FeedbackRequestFilter {
            feedback_type: Some(FeedbackType::Question),
            ..Default::default()
        };
        let results = feedback_store.list(&filter).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].question, "Q1");
    }

    #[test]
    fn test_feedback_request_delete() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        // Create task first (required for foreign key constraint)
        insert_test_task(&conn, "test-task");

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                task_id: "test-task".to_string(),
                feedback_type: FeedbackType::Question,
                question: "To be deleted".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        // Verify it exists
        assert!(feedback_store.get(feedback.id).unwrap().is_some());

        // Delete it
        feedback_store.delete(feedback.id).unwrap();

        // Verify it's gone
        assert!(feedback_store.get(feedback.id).unwrap().is_none());
    }

    #[test]
    fn test_feedback_record_is_terminal() {
        let record = FeedbackRequestRecord {
            id: FeedbackRequestId(1),
            task_id: "test-task".to_string(),
            feedback_type: FeedbackType::Question,
            question: "test".to_string(),
            options: None,
            content_dir: None,
            status: FeedbackStatus::Pending,
            response: None,
            created_at: "2025-01-01".to_string(),
            updated_at: "2025-01-01".to_string(),
            expires_at: None,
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
}
