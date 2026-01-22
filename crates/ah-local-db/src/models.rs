// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database models and persistence operations.
//!
//! This module contains database record types and their corresponding store types
//! for persisting Agent Harbor state. Key entities include:
//!
//! - [`LoopTaskRecord`]: First-class Task entity for the long-horizon loop driver,
//!   containing multiple sessions and tracking loop execution state.
//! - [`SessionRecord`]: Agent sessions that may optionally belong to a LoopTask.
//! - [`TaskRecord`]: Legacy task tracking for user intent and launch parameters.

use ah_domain_types::TaskStatus;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

// =============================================================================
// Loop Driver Types
// =============================================================================

/// Loop execution type that determines the execution strategy.
///
/// The Start-Up Agent analyzes the task and selects one of these strategies
/// based on task complexity, repository state, and user prompt.
///
/// See: specs/Public/Long-Horizon-Task-Execution.md for detailed strategy descriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LoopType {
    /// Single-shot execution for simple, self-contained tasks.
    /// No status file created, just Implementation Agent -> Done.
    OneOff,

    /// Multi-milestone execution following a status.org file.
    /// Start-Up Agent creates status file with milestones, then main loop executes.
    Planning,

    /// Research-oriented execution that may involve external API knowledge gathering.
    /// Used when task requires understanding external systems or specifications.
    Research,

    /// Custom loop behavior defined by the Start-Up Agent.
    /// Allows for specialized execution patterns not covered by standard strategies.
    Custom,

    /// Specification writing mode for creating detailed specs before implementation.
    /// Used for greenfield projects that need design documentation first.
    SpecWriting,
}

impl std::fmt::Display for LoopType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoopType::OneOff => write!(f, "ONE_OFF"),
            LoopType::Planning => write!(f, "PLANNING"),
            LoopType::Research => write!(f, "RESEARCH"),
            LoopType::Custom => write!(f, "CUSTOM"),
            LoopType::SpecWriting => write!(f, "SPEC_WRITING"),
        }
    }
}

impl FromStr for LoopType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_uppercase().as_str() {
            "ONE_OFF" | "ONEOFF" => Ok(LoopType::OneOff),
            "PLANNING" => Ok(LoopType::Planning),
            "RESEARCH" => Ok(LoopType::Research),
            "CUSTOM" => Ok(LoopType::Custom),
            "SPEC_WRITING" | "SPECWRITING" => Ok(LoopType::SpecWriting),
            _ => Err(format!("Unknown loop type: {}", s)),
        }
    }
}

/// Status of a loop task in its lifecycle.
///
/// Tracks the overall state of a long-horizon task execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopTaskStatus {
    /// Task has been created but not started
    Pending,
    /// Task is currently executing (sessions are running)
    Running,
    /// Task is paused, waiting for human feedback or intervention
    Paused,
    /// Task completed successfully (all milestones done or ONE_OFF finished)
    Completed,
    /// Task failed due to unrecoverable error
    Failed,
    /// Task was cancelled by user
    Cancelled,
}

impl std::fmt::Display for LoopTaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoopTaskStatus::Pending => write!(f, "pending"),
            LoopTaskStatus::Running => write!(f, "running"),
            LoopTaskStatus::Paused => write!(f, "paused"),
            LoopTaskStatus::Completed => write!(f, "completed"),
            LoopTaskStatus::Failed => write!(f, "failed"),
            LoopTaskStatus::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl FromStr for LoopTaskStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "pending" => Ok(LoopTaskStatus::Pending),
            "running" => Ok(LoopTaskStatus::Running),
            "paused" => Ok(LoopTaskStatus::Paused),
            "completed" => Ok(LoopTaskStatus::Completed),
            "failed" => Ok(LoopTaskStatus::Failed),
            "cancelled" => Ok(LoopTaskStatus::Cancelled),
            _ => Err(format!("Unknown loop task status: {}", s)),
        }
    }
}

/// Role of a session within a loop task.
///
/// Each session in the loop driver has a specific role that determines
/// its prompt template and expected behavior.
///
/// See: specs/Public/Long-Horizon-Task-Execution.md for role descriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionRole {
    /// Start-Up Agent: Analyzes task and selects execution strategy.
    Startup,
    /// Implementation Agent: Works on current milestone deliverables.
    Implementation,
    /// Coordinator Agent: Reviews implementation and selects reviewers.
    Coordinator,
    /// Review Agent: Performs specialized code review (security, style, etc.).
    Reviewer,
    /// Supervisor Agent: Merges fixes and decides next loop action.
    Supervisor,
}

impl std::fmt::Display for SessionRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionRole::Startup => write!(f, "startup"),
            SessionRole::Implementation => write!(f, "implementation"),
            SessionRole::Coordinator => write!(f, "coordinator"),
            SessionRole::Reviewer => write!(f, "reviewer"),
            SessionRole::Supervisor => write!(f, "supervisor"),
        }
    }
}

impl FromStr for SessionRole {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "startup" => Ok(SessionRole::Startup),
            "implementation" => Ok(SessionRole::Implementation),
            "coordinator" => Ok(SessionRole::Coordinator),
            "reviewer" => Ok(SessionRole::Reviewer),
            "supervisor" => Ok(SessionRole::Supervisor),
            _ => Err(format!("Unknown session role: {}", s)),
        }
    }
}

/// Unique identifier for a loop task in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoopTaskId(pub i64);

impl std::fmt::Display for LoopTaskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Database model for loop tasks.
///
/// A LoopTaskRecord represents a first-class Task entity in the long-horizon loop driver.
/// It contains one or more SessionRecords that execute the task's strategy.
///
/// This is separate from the legacy TaskRecord which tracks user intent and launch parameters.
///
/// See: specs/Public/Long-Horizon-Loop-Driver.status.org M9 for schema design.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopTaskRecord {
    /// Unique identifier for this loop task
    pub id: LoopTaskId,
    /// User's original task prompt/description
    pub prompt: String,
    /// Execution strategy selected by Start-Up Agent
    pub loop_type: LoopType,
    /// Arbitrary state data for the loop driver (JSON serialized).
    /// Contains strategy-specific state like current milestone, reviewer selections, etc.
    pub loop_state: serde_json::Value,
    /// Current iteration of the main loop (0-indexed).
    /// Incremented each time through the Implementation -> Coordinator -> Review -> Supervisor cycle.
    pub iteration: i32,
    /// Current status of this loop task
    pub status: LoopTaskStatus,
    /// Path to the workspace directory for this task.
    /// All sessions for this task operate within this workspace.
    pub workspace_path: Option<String>,
    /// Timestamp when this task was created (ISO 8601 format)
    pub created_at: String,
    /// Timestamp when this task was last updated (ISO 8601 format)
    pub updated_at: String,
}

impl LoopTaskRecord {
    /// Check if the task is in a terminal state (completed, failed, or cancelled)
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.status,
            LoopTaskStatus::Completed | LoopTaskStatus::Failed | LoopTaskStatus::Cancelled
        )
    }

    /// Check if the task is actively running
    pub fn is_active(&self) -> bool {
        matches!(self.status, LoopTaskStatus::Running)
    }
}

/// Parameters for creating a new loop task.
#[derive(Debug, Clone)]
pub struct CreateLoopTaskParams {
    /// User's task prompt/description
    pub prompt: String,
    /// Execution strategy (can be set by Start-Up Agent or defaulted)
    pub loop_type: LoopType,
    /// Initial loop state (typically empty object)
    pub loop_state: serde_json::Value,
    /// Path to workspace directory
    pub workspace_path: Option<String>,
}

impl Default for CreateLoopTaskParams {
    fn default() -> Self {
        Self {
            prompt: String::new(),
            loop_type: LoopType::OneOff,
            loop_state: serde_json::json!({}),
            workspace_path: None,
        }
    }
}

/// Parameters for updating a loop task.
#[derive(Debug, Clone, Default)]
pub struct UpdateLoopTaskParams {
    /// New loop type (if changing strategy)
    pub loop_type: Option<LoopType>,
    /// Updated loop state
    pub loop_state: Option<serde_json::Value>,
    /// New iteration count
    pub iteration: Option<i32>,
    /// New status
    pub status: Option<LoopTaskStatus>,
    /// Updated workspace path
    pub workspace_path: Option<Option<String>>,
}

/// Filter options for listing loop tasks.
#[derive(Debug, Clone, Default)]
pub struct LoopTaskFilter {
    /// Filter by status
    pub status: Option<LoopTaskStatus>,
    /// Filter by loop type
    pub loop_type: Option<LoopType>,
    /// Filter by workspace path prefix
    pub workspace_path_prefix: Option<String>,
    /// Maximum number of results to return
    pub limit: Option<i64>,
    /// Number of results to skip (for pagination)
    pub offset: Option<i64>,
}

// =============================================================================
// Legacy Task Types
// =============================================================================

/// Unique identifier for a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(pub u64);

/// Represents a task in the AH system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub name: String,
    pub description: String,
    pub status: TaskStatus,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub metadata: std::collections::HashMap<String, serde_json::Value>,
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
/// Sessions may optionally belong to a LoopTask (via `loop_task_id`).
/// When associated with a loop task, the session has a specific role
/// (implementation, coordinator, reviewer, supervisor) and iteration number.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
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

    // Loop task relationship fields (nullable for backwards compatibility)
    // Added in migration 5 for M9: Task/Session Database Schema
    /// Reference to the parent LoopTask (nullable FK to loop_tasks.id).
    /// When None, this is a standalone session not part of a loop task.
    pub loop_task_id: Option<i64>,

    /// Role of this session within its loop task.
    /// Only meaningful when loop_task_id is set.
    /// Values: "startup", "implementation", "coordinator", "reviewer", "supervisor"
    pub session_role: Option<String>,

    /// Iteration number of the loop when this session was created.
    /// Only meaningful when loop_task_id is set.
    /// Starts at 0 for the first iteration.
    pub session_iteration: Option<i32>,
}

impl SessionRecord {
    /// Get the parsed SessionRole if this session belongs to a loop task.
    pub fn get_session_role(&self) -> Option<SessionRole> {
        self.session_role.as_ref().and_then(|r| SessionRole::from_str(r).ok())
    }

    /// Check if this session belongs to a loop task.
    pub fn is_loop_task_session(&self) -> bool {
        self.loop_task_id.is_some()
    }
}

/// Database model for tasks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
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

impl TaskRecord {
    /// Create from a local Task.
    pub fn from_task(task: &Task) -> Self {
        Self {
            id: task.id.0 as i64,
            session_id: "".to_string(), // Will be set when creating task record
            prompt: task.description.clone(),
            repo_url: None,
            branch: None,
            commit: None,
            delivery: None,
            instances: None,
            labels: None,
            browser_automation: 1, // Default to enabled
            browser_profile: None,
            chatgpt_username: None,
            codex_workspace: None,
        }
    }

    /// Convert to a local Task.
    pub fn to_task(&self) -> crate::Result<Task> {
        let metadata = std::collections::HashMap::new(); // Default empty metadata

        Ok(Task {
            id: TaskId(self.id as u64),
            name: format!("Task {}", self.id),
            description: self.prompt.clone(),
            status: TaskStatus::Pending, // Default status
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            metadata,
        })
    }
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
///
/// Updated in M9 to support loop task relationship via nullable
/// loop_task_id, session_role, and session_iteration columns.
pub struct SessionStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> SessionStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    /// Insert a new session record.
    ///
    /// Includes loop task fields (loop_task_id, session_role, session_iteration)
    /// which are nullable for backwards compatibility.
    pub fn insert(&self, record: &SessionRecord) -> crate::Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO sessions (
                id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                loop_task_id, session_role, session_iteration
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
            params![
                record.id,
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
                record.loop_task_id,
                record.session_role,
                record.session_iteration
            ],
        )?;
        Ok(())
    }

    /// Get a session by its ID.
    ///
    /// Returns the full SessionRecord including loop task fields.
    pub fn get(&self, session_id: &str) -> crate::Result<Option<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   loop_task_id, session_role, session_iteration
            FROM sessions WHERE id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![session_id], |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                repo_id: row.get(1)?,
                workspace_id: row.get(2)?,
                agent_id: row.get(3)?,
                runtime_id: row.get(4)?,
                multiplexer_kind: row.get(5)?,
                mux_session: row.get(6)?,
                mux_window: row.get(7)?,
                pane_left: row.get(8)?,
                pane_right: row.get(9)?,
                pid_agent: row.get(10)?,
                status: row.get(11)?,
                log_path: row.get(12)?,
                workspace_path: row.get(13)?,
                started_at: row.get(14)?,
                ended_at: row.get(15)?,
                agent_config: row.get(16)?,
                runtime_config: row.get(17)?,
                loop_task_id: row.get(18)?,
                session_role: row.get(19)?,
                session_iteration: row.get(20)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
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

    /// Update a session record with all fields including loop task fields.
    pub fn update(&self, record: &SessionRecord) -> crate::Result<()> {
        self.conn.execute(
            r#"
            UPDATE sessions
            SET repo_id = ?, workspace_id = ?, agent_id = ?, runtime_id = ?,
                multiplexer_kind = ?, mux_session = ?, mux_window = ?, pane_left = ?,
                pane_right = ?, pid_agent = ?, status = ?, log_path = ?, workspace_path = ?,
                started_at = ?, ended_at = ?, agent_config = ?, runtime_config = ?,
                loop_task_id = ?, session_role = ?, session_iteration = ?
            WHERE id = ?
            "#,
            params![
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
                record.loop_task_id,
                record.session_role,
                record.session_iteration,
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
    ///
    /// Returns full SessionRecord including loop task fields.
    pub fn list(&self) -> crate::Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   loop_task_id, session_role, session_iteration
            FROM sessions
            ORDER BY started_at DESC
            "#,
        )?;

        let records = stmt.query_map([], |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                repo_id: row.get(1)?,
                workspace_id: row.get(2)?,
                agent_id: row.get(3)?,
                runtime_id: row.get(4)?,
                multiplexer_kind: row.get(5)?,
                mux_session: row.get(6)?,
                mux_window: row.get(7)?,
                pane_left: row.get(8)?,
                pane_right: row.get(9)?,
                pid_agent: row.get(10)?,
                status: row.get(11)?,
                log_path: row.get(12)?,
                workspace_path: row.get(13)?,
                started_at: row.get(14)?,
                ended_at: row.get(15)?,
                agent_config: row.get(16)?,
                runtime_config: row.get(17)?,
                loop_task_id: row.get(18)?,
                session_role: row.get(19)?,
                session_iteration: row.get(20)?,
            })
        })?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Link an existing session to a loop task.
    ///
    /// This is useful when a session was created before the loop task relationship
    /// was established, or when migrating existing sessions to the loop task model.
    pub fn link_to_loop_task(
        &self,
        session_id: &str,
        loop_task_id: i64,
        role: SessionRole,
        iteration: i32,
    ) -> crate::Result<()> {
        self.conn.execute(
            r#"
            UPDATE sessions
            SET loop_task_id = ?, session_role = ?, session_iteration = ?
            WHERE id = ?
            "#,
            params![loop_task_id, role.to_string(), iteration, session_id],
        )?;
        Ok(())
    }

    /// List sessions that are not linked to any loop task.
    ///
    /// These are standalone sessions that exist outside the loop driver framework.
    pub fn list_standalone(&self) -> crate::Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   loop_task_id, session_role, session_iteration
            FROM sessions
            WHERE loop_task_id IS NULL
            ORDER BY started_at DESC
            "#,
        )?;

        let records = stmt.query_map([], |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                repo_id: row.get(1)?,
                workspace_id: row.get(2)?,
                agent_id: row.get(3)?,
                runtime_id: row.get(4)?,
                multiplexer_kind: row.get(5)?,
                mux_session: row.get(6)?,
                mux_window: row.get(7)?,
                pane_left: row.get(8)?,
                pane_right: row.get(9)?,
                pid_agent: row.get(10)?,
                status: row.get(11)?,
                log_path: row.get(12)?,
                workspace_path: row.get(13)?,
                started_at: row.get(14)?,
                ended_at: row.get(15)?,
                agent_config: row.get(16)?,
                runtime_config: row.get(17)?,
                loop_task_id: row.get(18)?,
                session_role: row.get(19)?,
                session_iteration: row.get(20)?,
            })
        })?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }
}

/// Database operations for tasks.
pub struct TaskStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> TaskStore<'a> {
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    pub fn insert(&self, record: &TaskRecord) -> crate::Result<i64> {
        self.conn.execute(
            r#"
            INSERT INTO tasks (session_id, prompt, repo_url, branch, "commit", delivery, instances, labels, browser_automation, browser_profile, chatgpt_username, codex_workspace)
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

    pub fn get_by_session(&self, session_id: &str) -> crate::Result<Option<TaskRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, session_id, prompt, repo_url, branch, "commit", delivery, instances, labels, browser_automation, browser_profile, chatgpt_username, codex_workspace
            FROM tasks WHERE session_id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(params![session_id], |row| {
            Ok(TaskRecord {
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
// Loop Task Store
// =============================================================================

/// Database operations for loop tasks.
///
/// Provides CRUD operations and query methods for LoopTaskRecord entities.
/// Loop tasks are first-class entities that contain multiple sessions and
/// track the state of long-horizon task execution.
pub struct LoopTaskStore<'a> {
    conn: &'a rusqlite::Connection,
}

impl<'a> LoopTaskStore<'a> {
    /// Create a new LoopTaskStore with the given database connection.
    pub fn new(conn: &'a rusqlite::Connection) -> Self {
        Self { conn }
    }

    /// Create a new loop task and return its ID.
    ///
    /// The task is created with status=pending and iteration=0.
    pub fn create(&self, params: &CreateLoopTaskParams) -> crate::Result<LoopTaskRecord> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let loop_state_json = serde_json::to_string(&params.loop_state)?;

        self.conn.execute(
            r#"
            INSERT INTO loop_tasks (prompt, loop_type, loop_state, iteration, status, workspace_path, created_at, updated_at)
            VALUES (?, ?, ?, 0, 'pending', ?, ?, ?)
            "#,
            rusqlite::params![
                params.prompt,
                params.loop_type.to_string(),
                loop_state_json,
                params.workspace_path,
                now,
                now
            ],
        )?;

        let id = LoopTaskId(self.conn.last_insert_rowid());
        self.get(id)?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve created loop task"))
    }

    /// Get a loop task by its ID.
    pub fn get(&self, id: LoopTaskId) -> crate::Result<Option<LoopTaskRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, prompt, loop_type, loop_state, iteration, status, workspace_path, created_at, updated_at
            FROM loop_tasks WHERE id = ?
            "#,
        )?;

        let mut rows = stmt.query_map(rusqlite::params![id.0], |row| {
            let loop_type_str: String = row.get(2)?;
            let loop_state_str: String = row.get(3)?;
            let status_str: String = row.get(5)?;

            Ok(LoopTaskRecord {
                id: LoopTaskId(row.get(0)?),
                prompt: row.get(1)?,
                loop_type: LoopType::from_str(&loop_type_str).unwrap_or(LoopType::OneOff),
                loop_state: serde_json::from_str(&loop_state_str).unwrap_or(serde_json::json!({})),
                iteration: row.get(4)?,
                status: LoopTaskStatus::from_str(&status_str).unwrap_or(LoopTaskStatus::Pending),
                workspace_path: row.get(6)?,
                created_at: row.get(7)?,
                updated_at: row.get(8)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// Update a loop task with the given parameters.
    ///
    /// Only non-None fields in UpdateLoopTaskParams are updated.
    /// The updated_at timestamp is always refreshed.
    pub fn update(
        &self,
        id: LoopTaskId,
        params: &UpdateLoopTaskParams,
    ) -> crate::Result<LoopTaskRecord> {
        // First, fetch the current record to merge with updates
        let current = self
            .get(id)?
            .ok_or_else(|| crate::Error::generic(format!("Loop task {} not found", id)))?;

        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        let loop_type = params.loop_type.unwrap_or(current.loop_type);
        let loop_state = params.loop_state.clone().unwrap_or(current.loop_state);
        let iteration = params.iteration.unwrap_or(current.iteration);
        let status = params.status.unwrap_or(current.status);
        let workspace_path = match &params.workspace_path {
            Some(wp) => wp.clone(),
            None => current.workspace_path,
        };

        let loop_state_json = serde_json::to_string(&loop_state)?;

        self.conn.execute(
            r#"
            UPDATE loop_tasks
            SET loop_type = ?, loop_state = ?, iteration = ?, status = ?, workspace_path = ?, updated_at = ?
            WHERE id = ?
            "#,
            rusqlite::params![
                loop_type.to_string(),
                loop_state_json,
                iteration,
                status.to_string(),
                workspace_path,
                now,
                id.0
            ],
        )?;

        self.get(id)?
            .ok_or_else(|| crate::Error::generic("Failed to retrieve updated loop task"))
    }

    /// List loop tasks with optional filtering.
    pub fn list(&self, filter: &LoopTaskFilter) -> crate::Result<Vec<LoopTaskRecord>> {
        // Build the query dynamically based on filter options
        let mut sql = String::from(
            "SELECT id, prompt, loop_type, loop_state, iteration, status, workspace_path, created_at, updated_at FROM loop_tasks WHERE 1=1",
        );
        let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(status) = &filter.status {
            sql.push_str(" AND status = ?");
            param_values.push(Box::new(status.to_string()));
        }

        if let Some(loop_type) = &filter.loop_type {
            sql.push_str(" AND loop_type = ?");
            param_values.push(Box::new(loop_type.to_string()));
        }

        if let Some(prefix) = &filter.workspace_path_prefix {
            sql.push_str(" AND workspace_path LIKE ?");
            param_values.push(Box::new(format!("{}%", prefix)));
        }

        sql.push_str(" ORDER BY created_at DESC, id DESC");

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

        let records = stmt.query_map(param_refs.as_slice(), |row| {
            let loop_type_str: String = row.get(2)?;
            let loop_state_str: String = row.get(3)?;
            let status_str: String = row.get(5)?;

            Ok(LoopTaskRecord {
                id: LoopTaskId(row.get(0)?),
                prompt: row.get(1)?,
                loop_type: LoopType::from_str(&loop_type_str).unwrap_or(LoopType::OneOff),
                loop_state: serde_json::from_str(&loop_state_str).unwrap_or(serde_json::json!({})),
                iteration: row.get(4)?,
                status: LoopTaskStatus::from_str(&status_str).unwrap_or(LoopTaskStatus::Pending),
                workspace_path: row.get(6)?,
                created_at: row.get(7)?,
                updated_at: row.get(8)?,
            })
        })?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Delete a loop task by its ID.
    ///
    /// Note: This does NOT cascade delete associated sessions.
    /// Sessions with loop_task_id pointing to this task will have their
    /// loop_task_id set to NULL (if foreign key enforcement is enabled).
    pub fn delete(&self, id: LoopTaskId) -> crate::Result<()> {
        self.conn.execute(
            "DELETE FROM loop_tasks WHERE id = ?",
            rusqlite::params![id.0],
        )?;
        Ok(())
    }

    /// Get all sessions associated with a loop task.
    ///
    /// Returns sessions ordered by started_at timestamp (oldest first).
    pub fn get_sessions(&self, task_id: LoopTaskId) -> crate::Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   loop_task_id, session_role, session_iteration
            FROM sessions
            WHERE loop_task_id = ?
            ORDER BY started_at ASC
            "#,
        )?;

        let records = stmt.query_map(rusqlite::params![task_id.0], |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                repo_id: row.get(1)?,
                workspace_id: row.get(2)?,
                agent_id: row.get(3)?,
                runtime_id: row.get(4)?,
                multiplexer_kind: row.get(5)?,
                mux_session: row.get(6)?,
                mux_window: row.get(7)?,
                pane_left: row.get(8)?,
                pane_right: row.get(9)?,
                pid_agent: row.get(10)?,
                status: row.get(11)?,
                log_path: row.get(12)?,
                workspace_path: row.get(13)?,
                started_at: row.get(14)?,
                ended_at: row.get(15)?,
                agent_config: row.get(16)?,
                runtime_config: row.get(17)?,
                loop_task_id: row.get(18)?,
                session_role: row.get(19)?,
                session_iteration: row.get(20)?,
            })
        })?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Get sessions for a loop task filtered by role.
    pub fn get_sessions_by_role(
        &self,
        task_id: LoopTaskId,
        role: SessionRole,
    ) -> crate::Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   loop_task_id, session_role, session_iteration
            FROM sessions
            WHERE loop_task_id = ? AND session_role = ?
            ORDER BY started_at ASC
            "#,
        )?;

        let records = stmt.query_map(rusqlite::params![task_id.0, role.to_string()], |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                repo_id: row.get(1)?,
                workspace_id: row.get(2)?,
                agent_id: row.get(3)?,
                runtime_id: row.get(4)?,
                multiplexer_kind: row.get(5)?,
                mux_session: row.get(6)?,
                mux_window: row.get(7)?,
                pane_left: row.get(8)?,
                pane_right: row.get(9)?,
                pid_agent: row.get(10)?,
                status: row.get(11)?,
                log_path: row.get(12)?,
                workspace_path: row.get(13)?,
                started_at: row.get(14)?,
                ended_at: row.get(15)?,
                agent_config: row.get(16)?,
                runtime_config: row.get(17)?,
                loop_task_id: row.get(18)?,
                session_role: row.get(19)?,
                session_iteration: row.get(20)?,
            })
        })?;

        let mut result = Vec::new();
        for record in records {
            result.push(record?);
        }
        Ok(result)
    }

    /// Get the latest session for a loop task in a specific iteration.
    pub fn get_latest_session_for_iteration(
        &self,
        task_id: LoopTaskId,
        iteration: i32,
    ) -> crate::Result<Option<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, repo_id, workspace_id, agent_id, runtime_id, multiplexer_kind,
                   mux_session, mux_window, pane_left, pane_right, pid_agent, status,
                   log_path, workspace_path, started_at, ended_at, agent_config, runtime_config,
                   loop_task_id, session_role, session_iteration
            FROM sessions
            WHERE loop_task_id = ? AND session_iteration = ?
            ORDER BY started_at DESC
            LIMIT 1
            "#,
        )?;

        let mut rows = stmt.query_map(rusqlite::params![task_id.0, iteration], |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                repo_id: row.get(1)?,
                workspace_id: row.get(2)?,
                agent_id: row.get(3)?,
                runtime_id: row.get(4)?,
                multiplexer_kind: row.get(5)?,
                mux_session: row.get(6)?,
                mux_window: row.get(7)?,
                pane_left: row.get(8)?,
                pane_right: row.get(9)?,
                pid_agent: row.get(10)?,
                status: row.get(11)?,
                log_path: row.get(12)?,
                workspace_path: row.get(13)?,
                started_at: row.get(14)?,
                ended_at: row.get(15)?,
                agent_config: row.get(16)?,
                runtime_config: row.get(17)?,
                loop_task_id: row.get(18)?,
                session_role: row.get(19)?,
                session_iteration: row.get(20)?,
            })
        })?;

        match rows.next() {
            Some(Ok(record)) => Ok(Some(record)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// Increment the iteration counter for a loop task.
    ///
    /// Returns the new iteration value.
    pub fn increment_iteration(&self, id: LoopTaskId) -> crate::Result<i32> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        self.conn.execute(
            r#"
            UPDATE loop_tasks
            SET iteration = iteration + 1, updated_at = ?
            WHERE id = ?
            "#,
            rusqlite::params![now, id.0],
        )?;

        let task = self
            .get(id)?
            .ok_or_else(|| crate::Error::generic(format!("Loop task {} not found", id)))?;

        Ok(task.iteration)
    }
}

// =============================================================================
// Feedback Request Types (M11: Human Feedback Database & API)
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
/// A FeedbackRequestRecord represents a request for human feedback during loop
/// execution. Feedback requests may include rich HTML content served from a
/// content directory.
///
/// See: specs/Public/Long-Horizon-Loop-Driver.status.org M11
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackRequestRecord {
    /// Unique identifier for this feedback request
    pub id: FeedbackRequestId,
    /// Reference to the parent LoopTask
    pub loop_task_id: i64,
    /// Optional session ID that created this request
    pub session_id: Option<String>,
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
    /// Parent LoopTask ID
    pub loop_task_id: i64,
    /// Optional session ID that created this request
    pub session_id: Option<String>,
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
    /// Filter by loop task ID
    pub loop_task_id: Option<i64>,
    /// Filter by session ID
    pub session_id: Option<String>,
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
                loop_task_id, session_id, feedback_type, question, options,
                content_dir, status, created_at, updated_at, expires_at
            )
            VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?)
            "#,
            rusqlite::params![
                params.loop_task_id,
                params.session_id,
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
            SELECT id, loop_task_id, session_id, feedback_type, question, options,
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

    /// List feedback requests for a loop task.
    pub fn list_by_task(&self, task_id: LoopTaskId) -> crate::Result<Vec<FeedbackRequestRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, loop_task_id, session_id, feedback_type, question, options,
                   content_dir, status, response, created_at, updated_at, expires_at
            FROM feedback_requests
            WHERE loop_task_id = ?
            ORDER BY created_at DESC
            "#,
        )?;

        let records = stmt.query_map(rusqlite::params![task_id.0], Self::map_row)?;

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
            "SELECT id, loop_task_id, session_id, feedback_type, question, options, \
             content_dir, status, response, created_at, updated_at, expires_at \
             FROM feedback_requests WHERE 1=1",
        );
        let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

        if let Some(loop_task_id) = filter.loop_task_id {
            sql.push_str(" AND loop_task_id = ?");
            param_values.push(Box::new(loop_task_id));
        }

        if let Some(ref session_id) = filter.session_id {
            sql.push_str(" AND session_id = ?");
            param_values.push(Box::new(session_id.clone()));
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

    /// Get pending feedback requests for a loop task.
    pub fn list_pending_by_task(
        &self,
        task_id: LoopTaskId,
    ) -> crate::Result<Vec<FeedbackRequestRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, loop_task_id, session_id, feedback_type, question, options,
                   content_dir, status, response, created_at, updated_at, expires_at
            FROM feedback_requests
            WHERE loop_task_id = ? AND status = 'pending'
            ORDER BY created_at ASC
            "#,
        )?;

        let records = stmt.query_map(rusqlite::params![task_id.0], Self::map_row)?;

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
    fn map_row(row: &rusqlite::Row) -> rusqlite::Result<FeedbackRequestRecord> {
        let feedback_type_str: String = row.get(3)?;
        let options_str: Option<String> = row.get(5)?;
        let status_str: String = row.get(7)?;
        let response_str: Option<String> = row.get(8)?;

        Ok(FeedbackRequestRecord {
            id: FeedbackRequestId(row.get(0)?),
            loop_task_id: row.get(1)?,
            session_id: row.get(2)?,
            feedback_type: FeedbackType::from_str(&feedback_type_str)
                .unwrap_or(FeedbackType::Question),
            question: row.get(4)?,
            options: options_str.and_then(|s| serde_json::from_str(&s).ok()),
            content_dir: row.get(6)?,
            status: FeedbackStatus::from_str(&status_str).unwrap_or(FeedbackStatus::Pending),
            response: response_str.and_then(|s| serde_json::from_str(&s).ok()),
            created_at: row.get(9)?,
            updated_at: row.get(10)?,
            expires_at: row.get(11)?,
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

    /// Helper to create a minimal SessionRecord for testing.
    fn create_test_session(
        id: &str,
        loop_task_id: Option<i64>,
        role: Option<SessionRole>,
        iteration: Option<i32>,
    ) -> SessionRecord {
        SessionRecord {
            id: id.to_string(),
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
            status: "running".to_string(),
            log_path: None,
            workspace_path: Some("/test/workspace".to_string()),
            started_at: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            ended_at: None,
            agent_config: None,
            runtime_config: None,
            loop_task_id,
            session_role: role.map(|r| r.to_string()),
            session_iteration: iteration,
        }
    }

    // =========================================================================
    // LoopType tests
    // =========================================================================

    #[test]
    fn test_loop_type_display() {
        assert_eq!(LoopType::OneOff.to_string(), "ONE_OFF");
        assert_eq!(LoopType::Planning.to_string(), "PLANNING");
        assert_eq!(LoopType::Research.to_string(), "RESEARCH");
        assert_eq!(LoopType::Custom.to_string(), "CUSTOM");
        assert_eq!(LoopType::SpecWriting.to_string(), "SPEC_WRITING");
    }

    #[test]
    fn test_loop_type_from_str() {
        assert_eq!(LoopType::from_str("ONE_OFF").unwrap(), LoopType::OneOff);
        assert_eq!(LoopType::from_str("ONEOFF").unwrap(), LoopType::OneOff);
        assert_eq!(LoopType::from_str("planning").unwrap(), LoopType::Planning);
        assert_eq!(
            LoopType::from_str("SPEC_WRITING").unwrap(),
            LoopType::SpecWriting
        );
        assert!(LoopType::from_str("invalid").is_err());
    }

    #[test]
    fn test_loop_type_serde() {
        let loop_type = LoopType::Planning;
        let json = serde_json::to_string(&loop_type).unwrap();
        assert_eq!(json, "\"PLANNING\"");

        let parsed: LoopType = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, LoopType::Planning);
    }

    // =========================================================================
    // LoopTaskStatus tests
    // =========================================================================

    #[test]
    fn test_loop_task_status_display() {
        assert_eq!(LoopTaskStatus::Pending.to_string(), "pending");
        assert_eq!(LoopTaskStatus::Running.to_string(), "running");
        assert_eq!(LoopTaskStatus::Paused.to_string(), "paused");
        assert_eq!(LoopTaskStatus::Completed.to_string(), "completed");
        assert_eq!(LoopTaskStatus::Failed.to_string(), "failed");
        assert_eq!(LoopTaskStatus::Cancelled.to_string(), "cancelled");
    }

    #[test]
    fn test_loop_task_status_from_str() {
        assert_eq!(
            LoopTaskStatus::from_str("pending").unwrap(),
            LoopTaskStatus::Pending
        );
        assert_eq!(
            LoopTaskStatus::from_str("RUNNING").unwrap(),
            LoopTaskStatus::Running
        );
        assert!(LoopTaskStatus::from_str("invalid").is_err());
    }

    // =========================================================================
    // SessionRole tests
    // =========================================================================

    #[test]
    fn test_session_role_display() {
        assert_eq!(SessionRole::Startup.to_string(), "startup");
        assert_eq!(SessionRole::Implementation.to_string(), "implementation");
        assert_eq!(SessionRole::Coordinator.to_string(), "coordinator");
        assert_eq!(SessionRole::Reviewer.to_string(), "reviewer");
        assert_eq!(SessionRole::Supervisor.to_string(), "supervisor");
    }

    #[test]
    fn test_session_role_from_str() {
        assert_eq!(
            SessionRole::from_str("startup").unwrap(),
            SessionRole::Startup
        );
        assert_eq!(
            SessionRole::from_str("IMPLEMENTATION").unwrap(),
            SessionRole::Implementation
        );
        assert!(SessionRole::from_str("invalid").is_err());
    }

    // =========================================================================
    // LoopTaskRecord CRUD tests
    // =========================================================================

    #[test]
    fn test_loop_task_record_crud() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let store = LoopTaskStore::new(&conn);

        // Create a loop task
        let params = CreateLoopTaskParams {
            prompt: "Implement user authentication".to_string(),
            loop_type: LoopType::Planning,
            loop_state: serde_json::json!({"current_milestone": "M1"}),
            workspace_path: Some("/test/workspace".to_string()),
        };

        let task = store.create(&params).expect("Failed to create task");

        assert_eq!(task.prompt, "Implement user authentication");
        assert_eq!(task.loop_type, LoopType::Planning);
        assert_eq!(task.loop_state["current_milestone"], "M1");
        assert_eq!(task.iteration, 0);
        assert_eq!(task.status, LoopTaskStatus::Pending);
        assert_eq!(task.workspace_path, Some("/test/workspace".to_string()));

        // Read the task back
        let retrieved = store.get(task.id).expect("Failed to get task");
        assert!(retrieved.is_some());
        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.id, task.id);
        assert_eq!(retrieved.prompt, task.prompt);

        // Update the task
        let update_params = UpdateLoopTaskParams {
            status: Some(LoopTaskStatus::Running),
            iteration: Some(1),
            loop_state: Some(serde_json::json!({"current_milestone": "M2"})),
            ..Default::default()
        };

        let updated = store.update(task.id, &update_params).expect("Failed to update task");
        assert_eq!(updated.status, LoopTaskStatus::Running);
        assert_eq!(updated.iteration, 1);
        assert_eq!(updated.loop_state["current_milestone"], "M2");

        // Delete the task
        store.delete(task.id).expect("Failed to delete task");
        let deleted = store.get(task.id).expect("Failed to check deleted task");
        assert!(deleted.is_none());
    }

    #[test]
    fn test_loop_task_list_with_filter() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let store = LoopTaskStore::new(&conn);

        // Create multiple tasks with different statuses and types
        let task1 = store
            .create(&CreateLoopTaskParams {
                prompt: "Task 1".to_string(),
                loop_type: LoopType::OneOff,
                workspace_path: Some("/ws/project1".to_string()),
                ..Default::default()
            })
            .unwrap();

        let task2 = store
            .create(&CreateLoopTaskParams {
                prompt: "Task 2".to_string(),
                loop_type: LoopType::Planning,
                workspace_path: Some("/ws/project2".to_string()),
                ..Default::default()
            })
            .unwrap();

        let _task3 = store
            .create(&CreateLoopTaskParams {
                prompt: "Task 3".to_string(),
                loop_type: LoopType::Planning,
                workspace_path: Some("/other/project".to_string()),
                ..Default::default()
            })
            .unwrap();

        // Update task1 to running
        store
            .update(
                task1.id,
                &UpdateLoopTaskParams {
                    status: Some(LoopTaskStatus::Running),
                    ..Default::default()
                },
            )
            .unwrap();

        // List all tasks
        let all_tasks = store.list(&LoopTaskFilter::default()).unwrap();
        assert_eq!(all_tasks.len(), 3);

        // Filter by status
        let running_tasks = store
            .list(&LoopTaskFilter {
                status: Some(LoopTaskStatus::Running),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(running_tasks.len(), 1);
        assert_eq!(running_tasks[0].id, task1.id);

        // Filter by loop type
        let planning_tasks = store
            .list(&LoopTaskFilter {
                loop_type: Some(LoopType::Planning),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(planning_tasks.len(), 2);

        // Filter by workspace path prefix
        let ws_tasks = store
            .list(&LoopTaskFilter {
                workspace_path_prefix: Some("/ws/".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ws_tasks.len(), 2);

        // Test limit and offset
        let limited = store
            .list(&LoopTaskFilter {
                limit: Some(2),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(limited.len(), 2);

        let offset = store
            .list(&LoopTaskFilter {
                limit: Some(2),
                offset: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(offset.len(), 2);
        assert_eq!(offset[0].id, task2.id);
    }

    #[test]
    fn test_loop_task_increment_iteration() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let store = LoopTaskStore::new(&conn);

        let task = store
            .create(&CreateLoopTaskParams {
                prompt: "Test iteration".to_string(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(task.iteration, 0);

        let new_iteration = store.increment_iteration(task.id).unwrap();
        assert_eq!(new_iteration, 1);

        let new_iteration = store.increment_iteration(task.id).unwrap();
        assert_eq!(new_iteration, 2);

        let updated = store.get(task.id).unwrap().unwrap();
        assert_eq!(updated.iteration, 2);
    }

    #[test]
    fn test_loop_task_is_terminal() {
        let task = LoopTaskRecord {
            id: LoopTaskId(1),
            prompt: "test".to_string(),
            loop_type: LoopType::OneOff,
            loop_state: serde_json::json!({}),
            iteration: 0,
            status: LoopTaskStatus::Pending,
            workspace_path: None,
            created_at: "2025-01-01".to_string(),
            updated_at: "2025-01-01".to_string(),
        };

        assert!(!task.is_terminal());

        let mut completed_task = task.clone();
        completed_task.status = LoopTaskStatus::Completed;
        assert!(completed_task.is_terminal());

        let mut failed_task = task.clone();
        failed_task.status = LoopTaskStatus::Failed;
        assert!(failed_task.is_terminal());

        let mut cancelled_task = task.clone();
        cancelled_task.status = LoopTaskStatus::Cancelled;
        assert!(cancelled_task.is_terminal());
    }

    // =========================================================================
    // Task-Session relationship tests
    // =========================================================================

    #[test]
    fn test_task_session_relationship() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let task_store = LoopTaskStore::new(&conn);
        let session_store = SessionStore::new(&conn);

        // Create a loop task
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Multi-session task".to_string(),
                loop_type: LoopType::Planning,
                ..Default::default()
            })
            .unwrap();

        // Create sessions associated with the task
        let session1 = create_test_session(
            "session-1",
            Some(task.id.0),
            Some(SessionRole::Startup),
            Some(0),
        );
        session_store.insert(&session1).unwrap();

        let session2 = create_test_session(
            "session-2",
            Some(task.id.0),
            Some(SessionRole::Implementation),
            Some(0),
        );
        session_store.insert(&session2).unwrap();

        let session3 = create_test_session(
            "session-3",
            Some(task.id.0),
            Some(SessionRole::Coordinator),
            Some(0),
        );
        session_store.insert(&session3).unwrap();

        // Create a standalone session (not part of any task)
        let standalone = create_test_session("standalone-1", None, None, None);
        session_store.insert(&standalone).unwrap();

        // Get sessions for the task
        let task_sessions = task_store.get_sessions(task.id).unwrap();
        assert_eq!(task_sessions.len(), 3);

        // Get sessions by role
        let impl_sessions =
            task_store.get_sessions_by_role(task.id, SessionRole::Implementation).unwrap();
        assert_eq!(impl_sessions.len(), 1);
        assert_eq!(impl_sessions[0].id, "session-2");

        // Verify standalone sessions are separate
        let standalone_sessions = session_store.list_standalone().unwrap();
        assert_eq!(standalone_sessions.len(), 1);
        assert_eq!(standalone_sessions[0].id, "standalone-1");
    }

    #[test]
    fn test_session_loop_task_fields() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let task_store = LoopTaskStore::new(&conn);
        let session_store = SessionStore::new(&conn);

        // First create a loop task to satisfy FK constraint
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task for session".to_string(),
                ..Default::default()
            })
            .unwrap();

        // Create a session with loop task fields referencing the real task
        let session = create_test_session(
            "test-session",
            Some(task.id.0),
            Some(SessionRole::Reviewer),
            Some(3),
        );
        session_store.insert(&session).unwrap();

        // Retrieve and verify
        let retrieved = session_store.get("test-session").unwrap().unwrap();
        assert_eq!(retrieved.loop_task_id, Some(task.id.0));
        assert_eq!(retrieved.session_role, Some("reviewer".to_string()));
        assert_eq!(retrieved.session_iteration, Some(3));
        assert!(retrieved.is_loop_task_session());
        assert_eq!(retrieved.get_session_role(), Some(SessionRole::Reviewer));
    }

    #[test]
    fn test_link_session_to_loop_task() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let task_store = LoopTaskStore::new(&conn);
        let session_store = SessionStore::new(&conn);

        // Create a standalone session first
        let session = create_test_session("orphan-session", None, None, None);
        session_store.insert(&session).unwrap();

        // Create a loop task
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Link test".to_string(),
                ..Default::default()
            })
            .unwrap();

        // Link the session to the task
        session_store
            .link_to_loop_task("orphan-session", task.id.0, SessionRole::Implementation, 0)
            .unwrap();

        // Verify the link
        let linked = session_store.get("orphan-session").unwrap().unwrap();
        assert_eq!(linked.loop_task_id, Some(task.id.0));
        assert_eq!(linked.session_role, Some("implementation".to_string()));
        assert_eq!(linked.session_iteration, Some(0));

        // Verify it shows up in task sessions
        let task_sessions = task_store.get_sessions(task.id).unwrap();
        assert_eq!(task_sessions.len(), 1);
        assert_eq!(task_sessions[0].id, "orphan-session");
    }

    #[test]
    fn test_existing_sessions_work_without_loop_task() {
        // This test verifies backwards compatibility: sessions created without
        // loop task fields should still work correctly.
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let session_store = SessionStore::new(&conn);

        // Create a session without loop task fields (simulating legacy behavior)
        // Note: All FKs are NULL to avoid FK constraint issues in testing
        let session = SessionRecord {
            id: "legacy-session".to_string(),
            repo_id: None, // FK to repos - must be NULL or valid
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: Some("tmux".to_string()),
            mux_session: Some("test".to_string()),
            mux_window: Some(1),
            pane_left: None,
            pane_right: None,
            pid_agent: Some(12345),
            status: "running".to_string(),
            log_path: Some("/var/log/session.log".to_string()),
            workspace_path: Some("/home/user/project".to_string()),
            started_at: "2025-01-01T00:00:00.000Z".to_string(),
            ended_at: None,
            agent_config: Some("{}".to_string()),
            runtime_config: None,
            // Loop task fields are None (backwards compatible)
            loop_task_id: None,
            session_role: None,
            session_iteration: None,
        };

        session_store.insert(&session).unwrap();

        // Verify all operations work
        let retrieved = session_store.get("legacy-session").unwrap().unwrap();
        assert_eq!(retrieved.repo_id, None); // FK is NULL
        assert_eq!(retrieved.multiplexer_kind, Some("tmux".to_string()));
        assert!(!retrieved.is_loop_task_session());
        assert_eq!(retrieved.get_session_role(), None);

        // Update should work
        let mut updated = retrieved.clone();
        updated.status = "completed".to_string();
        updated.ended_at = Some("2025-01-01T01:00:00.000Z".to_string());
        session_store.update(&updated).unwrap();

        let after_update = session_store.get("legacy-session").unwrap().unwrap();
        assert_eq!(after_update.status, "completed");
        assert!(after_update.ended_at.is_some());

        // List should work
        let all_sessions = session_store.list().unwrap();
        assert!(!all_sessions.is_empty());

        // Standalone list should include this session
        let standalone = session_store.list_standalone().unwrap();
        assert_eq!(standalone.len(), 1);
        assert_eq!(standalone[0].id, "legacy-session");
    }

    #[test]
    fn test_get_latest_session_for_iteration() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();
        let task_store = LoopTaskStore::new(&conn);
        let session_store = SessionStore::new(&conn);

        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Iteration test".to_string(),
                ..Default::default()
            })
            .unwrap();

        // Create sessions for iteration 0
        let session1 = create_test_session(
            "iter0-session1",
            Some(task.id.0),
            Some(SessionRole::Implementation),
            Some(0),
        );
        session_store.insert(&session1).unwrap();

        // Simulate delay by creating a second session
        std::thread::sleep(std::time::Duration::from_millis(10));

        let session2 = create_test_session(
            "iter0-session2",
            Some(task.id.0),
            Some(SessionRole::Coordinator),
            Some(0),
        );
        session_store.insert(&session2).unwrap();

        // Create a session for iteration 1
        let session3 = create_test_session(
            "iter1-session1",
            Some(task.id.0),
            Some(SessionRole::Implementation),
            Some(1),
        );
        session_store.insert(&session3).unwrap();

        // Get latest for iteration 0 - should be session2 (most recent)
        let latest_iter0 = task_store.get_latest_session_for_iteration(task.id, 0).unwrap();
        assert!(latest_iter0.is_some());
        assert_eq!(latest_iter0.unwrap().id, "iter0-session2");

        // Get latest for iteration 1
        let latest_iter1 = task_store.get_latest_session_for_iteration(task.id, 1).unwrap();
        assert!(latest_iter1.is_some());
        assert_eq!(latest_iter1.unwrap().id, "iter1-session1");

        // Get latest for non-existent iteration
        let latest_iter99 = task_store.get_latest_session_for_iteration(task.id, 99).unwrap();
        assert!(latest_iter99.is_none());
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

        // First, create a loop task (required for FK)
        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task for feedback".to_string(),
                ..Default::default()
            })
            .unwrap();

        // Create a feedback request
        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: Some("test-session".to_string()),
                feedback_type: FeedbackType::Question,
                question: "What is your favorite color?".to_string(),
                options: None,
                content_dir: Some("test/content".to_string()),
                expires_at: None,
            })
            .unwrap();

        assert_eq!(feedback.loop_task_id, task.id.0);
        assert_eq!(feedback.session_id, Some("test-session".to_string()));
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

        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);
        let options = serde_json::json!([
            {"id": "a", "label": "Option A"},
            {"id": "b", "label": "Option B"},
            {"id": "c", "label": "Option C"}
        ]);

        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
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

        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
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

        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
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

        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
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

        let task_store = LoopTaskStore::new(&conn);
        let task1 = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Task 1".to_string(),
                ..Default::default()
            })
            .unwrap();
        let task2 = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Task 2".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);

        // Create feedback for task1
        feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task1.id.0,
                session_id: None,
                feedback_type: FeedbackType::Question,
                question: "Task 1 Question 1".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task1.id.0,
                session_id: None,
                feedback_type: FeedbackType::Confirmation,
                question: "Task 1 Question 2".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        // Create feedback for task2
        feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task2.id.0,
                session_id: None,
                feedback_type: FeedbackType::Options,
                question: "Task 2 Question 1".to_string(),
                options: Some(serde_json::json!([{"id": "a", "label": "A"}])),
                content_dir: None,
                expires_at: None,
            })
            .unwrap();

        // List feedback for task1
        let task1_feedback = feedback_store.list_by_task(task1.id).unwrap();
        assert_eq!(task1_feedback.len(), 2);

        // List feedback for task2
        let task2_feedback = feedback_store.list_by_task(task2.id).unwrap();
        assert_eq!(task2_feedback.len(), 1);
    }

    #[test]
    fn test_feedback_request_list_pending() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);

        // Create multiple feedback requests
        let fb1 = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
                feedback_type: FeedbackType::Question,
                question: "Pending question 1".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        let fb2 = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
                feedback_type: FeedbackType::Question,
                question: "Pending question 2".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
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
        let pending = feedback_store.list_pending_by_task(task.id).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].question, "Question 3");
    }

    #[test]
    fn test_feedback_request_filter() {
        let db = setup_test_db();
        let conn = db.connection().lock().unwrap();

        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);

        // Create various feedback requests
        feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: Some("session-1".to_string()),
                feedback_type: FeedbackType::Question,
                question: "Q1".to_string(),
                options: None,
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        let fb2 = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: Some("session-2".to_string()),
                feedback_type: FeedbackType::Options,
                question: "Q2".to_string(),
                options: Some(serde_json::json!([])),
                content_dir: None,
                expires_at: None,
            })
            .unwrap();
        feedback_store.respond(fb2.id, serde_json::json!("a")).unwrap();

        // Filter by session_id
        let filter = FeedbackRequestFilter {
            session_id: Some("session-1".to_string()),
            ..Default::default()
        };
        let results = feedback_store.list(&filter).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].session_id, Some("session-1".to_string()));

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

        let task_store = LoopTaskStore::new(&conn);
        let task = task_store
            .create(&CreateLoopTaskParams {
                prompt: "Test task".to_string(),
                ..Default::default()
            })
            .unwrap();

        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .create(&CreateFeedbackRequestParams {
                loop_task_id: task.id.0,
                session_id: None,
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
            loop_task_id: 1,
            session_id: None,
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
