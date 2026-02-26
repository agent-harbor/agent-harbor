// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQLite database management for local Agent Harbor state.
//!
//! This crate provides persistent storage for tasks, sessions, agent recordings,
//! and other local state using SQLite as the backing database.

pub mod connection;
pub mod migrations;
pub mod models;
pub mod schema;
pub mod tenant;

/// Result type for database operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Error type for database operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Migration error: {message}")]
    Migration { message: String },

    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Generic database error: {0}")]
    Generic(String),
}

impl Error {
    /// Create a new migration error.
    pub fn migration<S: Into<String>>(message: S) -> Self {
        Self::Migration {
            message: message.into(),
        }
    }

    /// Create a new generic database error.
    pub fn generic<S: Into<String>>(message: S) -> Self {
        Self::Generic(message.into())
    }
}

/// Database connection and management.
pub use connection::{
    Database, DatabaseBackend, HealthCheckResult, PoolConfig, PoolStats, PostgresConfig, SslMode,
};

/// Database models and operations.
pub use models::{
    AgentRecord,
    AgentStore,
    // Audit event types (M10 Audit milestone)
    AuditEventFilter,
    AuditEventId,
    AuditEventRecord,
    AuditEventStats,
    AuditEventStore,
    AuditEventType,
    // Branch catalog types
    BranchCatalogRecord,
    BranchCatalogStore,
    BranchStateDb,
    CreateAuditEventParams,
    // Feedback types (task-centric)
    CreateFeedbackRequestParams,
    // Task types (first-class user entity)
    CreateTaskParams,
    // Draft types
    DraftRecord,
    DraftStore,
    FeedbackRequestFilter,
    FeedbackRequestId,
    FeedbackRequestRecord,
    FeedbackRequestStore,
    FeedbackStatus,
    FeedbackType,
    // Filesystem operation types
    FsOperation,
    // Other types
    FsSnapshotRecord,
    FsSnapshotStore,
    KvStore,
    RepoRecord,
    RepoStore,
    // Repository catalog types (multi-repository support)
    RepositoryCatalogRecord,
    RepositoryCatalogStore,
    RepositoryMetadataRecord,
    RuntimeRecord,
    RuntimeStore,
    SessionRecord,
    SessionStore,
    TaskFilter,
    TaskId,
    TaskLaunchParamsRecord,
    TaskLaunchParamsStore,
    TaskRecord,
    TaskStore,
    UpdateFeedbackRequestParams,
    UpdateTaskParams,
};

/// Schema definitions and constants.
pub use schema::*;

/// Tenant isolation types for multi-tenant database access.
pub use tenant::{DEFAULT_TENANT_ID, SystemContext, SystemPrivilege, TenantContext, TenantId};

#[cfg(test)]
mod integration_tests {
    use super::*;

    /// Test creating an in-memory SQLite database and performing basic operations.
    #[tokio::test]
    async fn test_sqlite_backend_crud() {
        // Create in-memory SQLite database
        let db = Database::open_in_memory().await.unwrap();
        assert_eq!(db.backend(), DatabaseBackend::Sqlite);

        // Test task CRUD operations
        let tenant_ctx = TenantContext::default();
        let task_store = TaskStore::new(db.pool(), &tenant_ctx);

        // Create a task
        let create_params = CreateTaskParams {
            id: Some(TaskId("test-task-1".to_string())),
            prompt: "Test task prompt".to_string(),
            workspace_path: Some("/tmp/test".to_string()),
            repository_id: None,
            branch: None,
            models: None,
        };
        let created_task = task_store.create(&create_params).await.unwrap();
        assert_eq!(created_task.id.0, "test-task-1");
        assert_eq!(created_task.prompt, "Test task prompt");
        assert_eq!(created_task.status, "pending");

        // Read the task
        let retrieved_task = task_store
            .get(&TaskId("test-task-1".to_string()))
            .await
            .unwrap()
            .expect("Task should exist");
        assert_eq!(retrieved_task.id, created_task.id);
        assert_eq!(retrieved_task.prompt, created_task.prompt);

        // Update the task
        let update_params = UpdateTaskParams {
            status: Some("running".to_string()),
            workspace_path: None,
            repository_id: None,
            branch: None,
            models: None,
        };
        let updated_task = task_store
            .update(&TaskId("test-task-1".to_string()), &update_params)
            .await
            .unwrap();
        assert_eq!(updated_task.status, "running");

        // List tasks
        let filter = TaskFilter {
            status: Some("running".to_string()),
            ..Default::default()
        };
        let tasks = task_store.list(&filter).await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id.0, "test-task-1");

        // Delete the task
        task_store.delete(&TaskId("test-task-1".to_string())).await.unwrap();
        let deleted_task = task_store.get(&TaskId("test-task-1".to_string())).await.unwrap();
        assert!(deleted_task.is_none());
    }

    /// Test that migrations are applied correctly on a fresh database.
    #[tokio::test]
    async fn test_migration_sqlite() {
        // Create in-memory SQLite database (migrations run automatically)
        let db = Database::open_in_memory().await.unwrap();

        // Verify that key tables exist by attempting to query them
        let tenant_ctx = TenantContext::default();
        let task_store = TaskStore::new(db.pool(), &tenant_ctx);
        let tasks = task_store
            .list(&TaskFilter {
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(tasks.len(), 0); // Should be empty but queryable

        let session_store = SessionStore::new(db.pool(), &tenant_ctx);
        let sessions = session_store.list().await.unwrap();
        assert_eq!(sessions.len(), 0); // Should be empty but queryable

        let repo_store = RepoStore::new(db.pool(), &tenant_ctx);
        let repos = repo_store.list().await.unwrap();
        assert_eq!(repos.len(), 0); // Should be empty but queryable
    }

    /// Test session CRUD operations.
    #[tokio::test]
    async fn test_session_store() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        // Create required foreign key references first
        // 1. Create a task
        let task_store = TaskStore::new(db.pool(), &tenant_ctx);
        let task_params = CreateTaskParams {
            id: Some(TaskId("test-task-1".to_string())),
            prompt: "Test task".to_string(),
            workspace_path: None,
            repository_id: None,
            branch: None,
            models: None,
        };
        task_store.create(&task_params).await.unwrap();

        // 2. Create an agent
        let agent_store = AgentStore::new(db.pool(), &tenant_ctx);
        let agent = AgentRecord {
            id: 0, // Will be auto-incremented to 1
            name: "test-agent".to_string(),
            version: "1.0".to_string(),
            metadata: None,
        };
        let agent_id = agent_store.insert(&agent).await.unwrap();

        // 3. Create a runtime
        let runtime_store = RuntimeStore::new(db.pool(), &tenant_ctx);
        let runtime = RuntimeRecord {
            id: 0, // Will be auto-incremented to 1
            type_: "local".to_string(),
            devcontainer_path: None,
            metadata: None,
        };
        let runtime_id = runtime_store.insert(&runtime).await.unwrap();

        // Now create a session with valid foreign key references
        let session = SessionRecord {
            id: "test-session-1".to_string(),
            task_id: Some("test-task-1".to_string()),
            repo_id: None,
            workspace_id: None,
            agent_id: Some(agent_id),
            runtime_id: Some(runtime_id),
            multiplexer_kind: None,
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "running".to_string(),
            log_path: None,
            workspace_path: None,
            started_at: chrono::Utc::now().to_rfc3339(),
            ended_at: None,
            agent_config: None,
            runtime_config: None,
        };
        session_store.insert(&session).await.unwrap();

        // Read the session
        let retrieved = session_store
            .get("test-session-1")
            .await
            .unwrap()
            .expect("Session should exist");
        assert_eq!(retrieved.id, "test-session-1");
        assert_eq!(retrieved.status, "running");

        // Update session status
        session_store
            .update_status(
                "test-session-1",
                "completed",
                Some(&chrono::Utc::now().to_rfc3339()),
            )
            .await
            .unwrap();

        let updated = session_store
            .get("test-session-1")
            .await
            .unwrap()
            .expect("Session should exist");
        assert_eq!(updated.status, "completed");
        assert!(updated.ended_at.is_some());
    }

    /// Test repository store operations.
    #[tokio::test]
    async fn test_repo_store() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let repo_store = RepoStore::new(db.pool(), &tenant_ctx);

        // Create a repository
        let repo = RepoRecord {
            id: 0, // Will be auto-incremented
            vcs: "git".to_string(),
            root_path: Some("/tmp/test-repo".to_string()),
            remote_url: Some("https://github.com/test/repo.git".to_string()),
            default_branch: Some("main".to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        let repo_id = repo_store.insert(&repo).await.unwrap();
        assert!(repo_id > 0);

        // Read by ID
        let retrieved = repo_store.get_by_id(repo_id).await.unwrap().expect("Repo should exist");
        assert_eq!(retrieved.vcs, "git");

        // Read by root path
        let by_path = repo_store
            .get_by_root_path("/tmp/test-repo")
            .await
            .unwrap()
            .expect("Repo should exist");
        assert_eq!(by_path.id, repo_id);
    }

    /// Test audit event store operations (M10 milestone).
    #[tokio::test]
    async fn test_audit_event_store() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let audit_store = AuditEventStore::new(db.pool(), &tenant_ctx);

        // Create an audit event
        let params = CreateAuditEventParams {
            session_id: Some("test-session".to_string()),
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::FsAccessDecision,
            path: "/etc/passwd".to_string(),
            operation: FsOperation::Read,
            pid: 1234,
            allowed: false,
            reason: Some("Blacklisted path".to_string()),
            details: None,
        };
        let event = audit_store.create(&params).await.unwrap();
        let event_id = event.id;
        assert!(event_id.0 > 0);

        // Read the event
        let retrieved = audit_store.get(event_id).await.unwrap().expect("Event should exist");
        assert_eq!(retrieved.path, "/etc/passwd");
        assert!(!retrieved.allowed);

        // List events with filter
        let filter = AuditEventFilter {
            session_id: Some("test-session".to_string()),
            denied_only: true,
            ..Default::default()
        };
        let events = audit_store.list(&filter).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].path, "/etc/passwd");

        // Get statistics
        let stats = audit_store.stats().await.unwrap();
        assert_eq!(stats.total_events, 1);
        assert_eq!(stats.denied_events, 1);
        assert_eq!(stats.allowed_events, 0);
    }

    /// Test database backend detection from URL.
    #[test]
    fn test_backend_detection_from_url() {
        assert_eq!(
            DatabaseBackend::from_url("sqlite::memory:"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("sqlite:./db.sqlite"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgres://localhost/db"),
            Some(DatabaseBackend::Postgres)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgresql://user:pass@host:5432/db"),
            Some(DatabaseBackend::Postgres)
        );
        assert_eq!(DatabaseBackend::from_url("invalid://"), None);
        assert_eq!(DatabaseBackend::from_url("mysql://localhost/db"), None);
    }

    /// Test pool configuration validation.
    #[test]
    fn test_pool_config_validation() {
        // Valid configuration
        let config = PoolConfig::default();
        assert!(config.validate().is_ok());

        // Invalid: max_connections is 0
        let config = PoolConfig {
            max_connections: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: min_connections > max_connections
        let config = PoolConfig {
            min_connections: 10,
            max_connections: 5,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: connect_timeout is 0
        let config = PoolConfig {
            connect_timeout: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }
}
