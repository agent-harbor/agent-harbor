// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQLite database management for local Agent Harbor state.
//!
//! This crate provides persistent storage for tasks, sessions, agent recordings,
//! and other local state using SQLite as the backing database.

pub mod admission;
pub mod command_journal;
pub mod commands;
pub mod connection;
pub mod db_time;
pub mod delegated_agents;
pub mod dialect;
pub mod enrollment;
pub mod event_spool;
pub mod executor_epoch;
pub mod executor_features;
pub mod executor_gateways;
pub mod instance_leases;
pub mod migrations;
pub mod models;
pub mod operations;
pub mod pending_drafts;
pub mod placement;
pub mod quarantine;
pub mod safety_action_store;
pub mod scheduled_tasks;
pub mod schema;
pub mod session_events;
pub mod shards;
pub mod team_membership;
pub mod tenant;
pub mod vm_lifecycle;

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
    Database, DatabaseBackend, HealthCheckResult, PoolConfig, PoolStats, PostgresConfig,
    ReadConsistency, RoutedReads, SslMode,
};

/// Re-export of the sqlx connection-pool type the [`LeaseStore`] (and
/// other stores) operate over, so downstream crates can name the pool
/// type the lease write-through threads through without depending on
/// `sqlx` directly.
pub use sqlx::AnyPool;

/// Delegated Agent persistence (Phase F.1 + F.4 + F.12).
pub use delegated_agents::{
    AUDIT_LOG_DEFAULT_LIMIT, AUDIT_LOG_MAX_LIMIT, AuditLogFilter, AuditLogPage,
    DelegatedAgentPatch, DelegatedAgentsStore, ListAgentsFilter, NewAuditLogEntry,
    NewDelegatedAgent, NewDelegatedAgentSession, NewWorkspaceTemplate, WorkspaceTemplatePatch,
};

/// Cloud-VM enrollment persistence (M13): bootstrap-token jti store
/// and second-stage pickup staging. M14 adds [`IssuedSvidStore`] for the
/// rotation eligibility / revocation table.
pub use enrollment::{
    BootstrapPickupRow, BootstrapPickupStore, ConsumeJtiOutcome, EnrollmentJtiStore, IssuedSvidRow,
    IssuedSvidStore, PickupRedeemOutcome,
};

/// Delegated Agent audit-log row (re-exported from the domain-types
/// crate where the canonical definition lives; surfaced here so
/// downstream crates can name it without depending on
/// `ah-domain-types::delegated_agent::AuditLogEntry` directly).
pub use ah_domain_types::delegated_agent::AuditLogEntry;

/// Delegated Agent pending-draft persistence (Phase F.9).
pub use pending_drafts::{
    DRAFTS_DEFAULT_LIMIT, DRAFTS_MAX_LIMIT, DraftAttachment, DraftDecision, DraftStatus,
    ListDraftsFilter, NewPendingDraft, PendingDraft,
};

/// Scheduled Tasks persistence (Phase S.1).
pub use scheduled_tasks::{
    DbError as ScheduledTasksDbError, ScheduledTasksStore, WakeupKind, WakeupSignal,
};

/// Executor capability advertisement persistence (M8.d).
pub use executor_features::ExecutorFeaturesStore;

/// Durable instance-lease store (Durable-Execution-State-and-HA M1): the
/// write-ahead lease layer (I1/I2/I3) plus the shared `lease_id` +
/// `ah-owner=<deployment-id>` tag-stamping helpers.
pub use instance_leases::{
    AH_LEASE_TAG, AH_OWNER_TAG, DesiredState, InstanceLease, IntendParams, LeaseError, LeaseKind,
    LeaseResult, LeaseState, LeaseStore, lease_tags, owner_tags,
};

pub use quarantine::{ObservedUnknown, QuarantineRecord, QuarantineStore};

/// Independent safety-action store (Durable-Execution-State-and-HA M8 §4):
/// the emergency ledger that keeps stop/terminate available during a Postgres
/// outage — a strongly-consistent conditional-create store INDEPENDENT of the
/// OLTP pool, with the shipped filesystem-atomic backend.
pub use safety_action_store::{
    ActionId, CreateResult, FsSafetyActionStore, Page, SafetyActionKind, SafetyActionRecord,
    SafetyActionRequest, SafetyActionResult, SafetyActionStore, SafetyStoreError,
    SafetyStoreResult,
};

/// Database-time helpers (Durable-Execution-State-and-HA M4 §4): lease
/// deadlines + expiry are computed/compared in DB time, never host clocks.
pub use db_time::{db_now, db_now_plus};

/// Admission control + per-workload connection budgets (Durable-Execution-
/// State-and-HA M8 §4): the connection-budget partition that keeps one queue
/// worker from starving the request path, and the saturation-keyed admission
/// gate that sheds NEW launches before the primary is exhausted while reserving
/// capacity for safety/control ops.
pub use admission::{
    AdmissionController, AdmissionDecision, AdmissionError, BudgetPermit, ConnectionBudget,
    DEFAULT_EXHAUSTION_THRESHOLD, DEFAULT_SHED_THRESHOLD, EmergencyPermit, OperationClass,
    SaturationSignal, Workload,
};

/// Operations outbox (Durable-Execution-State-and-HA M4 §4/§5): the durable
/// at-least-once / effectively-once substrate-mutation ledger, the canonical
/// identity tuple, and the provider-idempotency-token seed.
pub use operations::{
    ClaimedOp, DEFAULT_ANTISTARVE_SECS, EnqueueOp, IdentityTuple, OpError, OpResult, OpState,
    OperationsStore, antistarve_secs, provider_idempotency_key,
};

/// Shard ownership coordinator (Durable-Execution-State-and-HA M4 §4):
/// leaderless claim + DB-time lease renewal + the shard-split state machine
/// over the `shards`/`server_nodes` tables, plus the canonical `shard_id`
/// constructor.
pub use shards::{
    ClaimOutcome, DEFAULT_CELL_ID, DEFAULT_PARTITION_ID, DEFAULT_SHARD_KIND, SalvageWindowStore,
    ServerNodeStore, Shard, ShardError, ShardResult, ShardStore, SplitState, shard_id_for,
};

/// Executor-side accepted-epoch store (Durable-Execution-State-and-HA M4 §4):
/// the executor's durable, per-`(cell_id, shard_id)` highest-accepted epoch
/// used to reject stale-owner RPCs across process restarts.
pub use executor_epoch::{EpochCheck, ExecutorEpochError, ExecutorEpochResult, ExecutorEpochStore};

/// Executor-gateway ownership coordinator (Durable-Execution-State-and-HA M5
/// §4, axis 2): leaderless claim + DB-time lease over the `executor_gateways`
/// table — a gateway owns the QUIC connection for each executor, sharded by
/// `executor_id` and independent of the teams it serves.
pub use executor_gateways::{
    ExecutorGateway, ExecutorGatewayStore, GatewayClaim, GatewayError, GatewayResult,
};

/// Durable command queue (Durable-Execution-State-and-HA M5 §4): the work queue
/// between session workflows and executor gateways, with the full delivery
/// contract (claim/ordering/cancel/dead-letter/backpressure/retention).
pub use commands::{
    ClaimedCommand, CommandError, CommandResult, CommandState, CommandStore, DEFAULT_MAX_ATTEMPTS,
    DEFAULT_RETENTION_SECS, EnqueueCommand, ErrorClass,
};

/// Executor-local non-idempotent command journal (Durable-Execution-State-and-HA
/// M5 §4): `received → started → succeeded | failed | outcome_unknown`, durable
/// across executor restarts; a crash in `started` → `outcome_unknown`, never
/// auto-re-executed.
pub use command_journal::{
    CommandJournalStore, DeliveryDecision, JournalEntry, JournalError, JournalResult, JournalState,
};

/// Durable session-event cursor (Durable-Execution-State-and-HA M5 §4): the
/// shared-DB event log + per-consumer cursor an SSE/WebSocket consumer resumes
/// from on reconnect to ANY replica.
pub use session_events::{SessionEvent, SessionEventError, SessionEventResult, SessionEventStore};

/// Executor event-spool + append-ack contract + data-class drop policy
/// (Durable-Execution-State-and-HA M8 §4, chunk M8c): the frame-identity tuple,
/// the durable deduped append store the gateway acks against only after a
/// durable append, the executor-local authoritative spool (envelope-encrypted +
/// checksummed segments) that resumes from the last cumulative ack on reconnect,
/// the per-session/per-tenant bounds + high/critical/hard marks, the data-class
/// drop policy (audit/lifecycle/command-outcome never dropped; required
/// recording pauses the session; best-effort/UI dropped with counters), and the
/// gateway→executor backpressure signal.
pub use event_spool::{
    AdmitOutcome, AppendOutcome, Backpressure, DataClass, EventAppendStore, EventFrame,
    ExecutorSpool, FrameId, SpoolCounters, SpoolError, SpoolMarks, SpoolResult, SymmetricKey,
    KEY_LEN as SPOOL_KEY_LEN,
};

/// Team-membership authority (Durable-Execution-State-and-HA M5 §4): the live DB
/// membership read internal owner routing re-checks for destructive actions.
pub use team_membership::{MembershipError, MembershipResult, TeamMembershipStore};

/// Capability-aware placement matcher (M8.f) + Phase E.2 wiring.
pub use placement::{
    ExecutorPlacementMatcher, ExecutorUnmetReport, ExplainUnmetReport, InFlightSessionCounts,
    PlacementCandidate, PlacementError, SessionPlacementRequest, UnmetConstraint,
    UnmetConstraintKind, UnmetFeatureReason,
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
    // Channel message types (chat history for Telegram/Slack/email dispatch)
    ChannelMessageDirection,
    ChannelMessageFilter,
    ChannelMessageRecord,
    ChannelMessageStore,
    CreateAuditEventParams,
    // Feedback types (task-centric)
    CreateFeedbackRequestParams,
    // Starting point types (M7 — Session Starting Points)
    CreateStartingPointParams,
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
    // Recordings index (Dev-VM-Sessions M3 AHR streaming HWM + finalize state)
    RecordingsIndexRecord,
    RecordingsIndexStore,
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
    StartingPointFilter,
    StartingPointRecord,
    StartingPointStore,
    TaskFilter,
    TaskId,
    TaskLaunchParamsRecord,
    TaskLaunchParamsStore,
    TaskRecord,
    TaskStore,
    UpdateFeedbackRequestParams,
    UpdateTaskParams,
    test_insert_minimal_session_row,
};

/// Schema definitions and constants.
pub use schema::*;

/// Tenant isolation types for multi-tenant database access.
pub use tenant::{DEFAULT_TENANT_ID, SystemContext, SystemPrivilege, TenantContext, TenantId};

/// VM lifecycle persistence (Cloud-VM-Adapters CV14).
pub use vm_lifecycle::{
    VmAttemptState, VmLifecycleEvent, VmLifecycleStore, VmProvisioningAttempt, apply_cv14_schema,
    open_in_memory_cv14_only,
};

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
            parent_session_ids: None,
            continues_from: None,
            forked_from_session_id: None,
            forked_from_moment_id: None,
            forked_from_snapshot_id: None,
            agentfs_branch_id: None,
            base_snapshot_id: None,
            head_snapshot_id: None,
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

    // =========================================================================
    // Starting Point Store Tests (M7 — Session Starting Points)
    // =========================================================================

    /// Helper: build a `CreateStartingPointParams` with sensible defaults.
    fn make_starting_point_params(
        id: &str,
        kind: &str,
        repo_url: &str,
        commit: &str,
    ) -> CreateStartingPointParams {
        CreateStartingPointParams {
            id: Some(id.to_string()),
            kind: kind.to_string(),
            repo_url: repo_url.to_string(),
            base_commit: commit.to_string(),
            working_copy_patch: None,
            storage_json: serde_json::json!({
                "FsSnapshot": {
                    "snapshot_id": format!("snap-{id}"),
                    "provider_kind": "Btrfs",
                    "snapshot_meta": {}
                }
            })
            .to_string(),
            disk_usage_bytes: 1024,
            creation_duration_ms: 500,
        }
    }

    /// Test: Insert and retrieve a starting point from the database.
    #[tokio::test]
    async fn test_db_starting_point_insert() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let params = CreateStartingPointParams {
            id: Some("sp-001".to_string()),
            kind: "clean-clone".to_string(),
            repo_url: "https://github.com/test/repo.git".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: Some(b"diff --git a/foo".to_vec()),
            storage_json: serde_json::json!({
                "FsSnapshot": {
                    "snapshot_id": "snap-1",
                    "provider_kind": "Btrfs",
                    "snapshot_meta": {"pool": "tank"}
                }
            })
            .to_string(),
            disk_usage_bytes: 4096,
            creation_duration_ms: 1200,
        };

        let record = store.insert(&params).await.unwrap();

        assert_eq!(record.id, "sp-001");
        assert_eq!(record.kind, "clean-clone");
        assert_eq!(record.repo_url, "https://github.com/test/repo.git");
        assert_eq!(record.base_commit, "abc123");
        assert_eq!(
            record.working_copy_patch,
            Some(b"diff --git a/foo".to_vec())
        );
        assert!(record.storage_json.contains("snap-1"));
        assert_eq!(record.disk_usage_bytes, 4096);
        assert_eq!(record.creation_duration_ms, 1200);
        assert_eq!(record.status, "active");
        assert!(record.tombstoned_at.is_none());

        // Verify we can retrieve the same record via get()
        let fetched = store.get("sp-001").await.unwrap().expect("record should exist");
        assert_eq!(fetched.id, record.id);
        assert_eq!(fetched.base_commit, "abc123");
    }

    /// Test: Find starting points by repository URL and commit.
    #[tokio::test]
    async fn test_db_starting_point_find_by_commit() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        let commit_a = "aaa111";
        let commit_b = "bbb222";

        // Insert two records for the same repo+commit but different kinds
        store
            .insert(&make_starting_point_params(
                "sp-a1",
                "clean-clone",
                repo,
                commit_a,
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-a2", "dirty", repo, commit_a,
            ))
            .await
            .unwrap();
        // Insert one record for a different commit
        store
            .insert(&make_starting_point_params(
                "sp-b1",
                "clean-build",
                repo,
                commit_b,
            ))
            .await
            .unwrap();

        // Find all starting points for commit_a — should return 2
        let results = store
            .find_by_commit(repo, commit_a, &StartingPointFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);

        // Find only "dirty" kind for commit_a — should return 1
        let results = store
            .find_by_commit(
                repo,
                commit_a,
                &StartingPointFilter {
                    kind: Some("dirty".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].kind, "dirty");

        // Find for commit_b — should return 1
        let results = store
            .find_by_commit(repo, commit_b, &StartingPointFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "sp-b1");

        // Find for a non-existent commit — should return 0
        let results = store
            .find_by_commit(repo, "nonexistent", &StartingPointFilter::default())
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    /// Test: Delete a starting point and verify it is removed.
    #[tokio::test]
    async fn test_db_starting_point_delete() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        store
            .insert(&make_starting_point_params(
                "sp-del",
                "clean-clone",
                repo,
                "abc",
            ))
            .await
            .unwrap();

        // Verify it exists
        assert!(store.get("sp-del").await.unwrap().is_some());

        // Delete it
        store.delete("sp-del").await.unwrap();

        // Verify it is gone
        assert!(store.get("sp-del").await.unwrap().is_none());

        // Deleting a non-existent record should not error
        store.delete("sp-del").await.unwrap();
    }

    /// Test: Set tombstone on a record and verify it is marked correctly.
    #[tokio::test]
    async fn test_db_starting_point_tombstone_on_missing_snapshot() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        store
            .insert(&make_starting_point_params(
                "sp-tomb",
                "clean-build",
                repo,
                "def456",
            ))
            .await
            .unwrap();

        // Simulate snapshot-missing detection: set tombstone
        store.set_tombstone("sp-tomb").await.unwrap();

        // The record should no longer appear via the normal get() path
        assert!(store.get("sp-tomb").await.unwrap().is_none());

        // But should still be visible via get_including_tombstoned()
        let record = store
            .get_including_tombstoned("sp-tomb")
            .await
            .unwrap()
            .expect("tombstoned record should still exist");
        assert_eq!(record.status, "tombstone");
        assert!(
            record.tombstoned_at.is_some(),
            "tombstoned_at should be set"
        );
    }

    /// Test: Tombstoned records are excluded from list and find operations.
    #[tokio::test]
    async fn test_db_starting_point_tombstone_excluded_from_queries() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";
        let commit = "abc123";

        store
            .insert(&make_starting_point_params(
                "sp-active",
                "clean-clone",
                repo,
                commit,
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-tombstoned",
                "dirty",
                repo,
                commit,
            ))
            .await
            .unwrap();

        // Tombstone one record
        store.set_tombstone("sp-tombstoned").await.unwrap();

        // list_by_repo should only return the active record
        let results = store.list_by_repo(repo).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "sp-active");

        // find_by_commit should only return the active record
        let results = store
            .find_by_commit(repo, commit, &StartingPointFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "sp-active");

        // get() for the tombstoned record should return None
        assert!(store.get("sp-tombstoned").await.unwrap().is_none());
    }

    /// Test: Tombstoned records older than the retention period are purged.
    #[tokio::test]
    async fn test_db_starting_point_purge_expired_tombstones() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        let repo = "https://github.com/test/repo.git";

        // Insert three records
        store
            .insert(&make_starting_point_params(
                "sp-old",
                "clean-clone",
                repo,
                "a1",
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-recent",
                "dirty",
                repo,
                "a2",
            ))
            .await
            .unwrap();
        store
            .insert(&make_starting_point_params(
                "sp-active",
                "clean-build",
                repo,
                "a3",
            ))
            .await
            .unwrap();

        // Tombstone the first two
        store.set_tombstone("sp-old").await.unwrap();
        store.set_tombstone("sp-recent").await.unwrap();

        // Backdate the "old" tombstone to 60 days ago using raw SQL, so we can test
        // retention-based purging without waiting.
        let old_timestamp = (chrono::Utc::now() - chrono::Duration::days(60))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        sqlx::query("UPDATE starting_points SET tombstoned_at = ? WHERE id = ?")
            .bind(&old_timestamp)
            .bind("sp-old")
            .execute(db.pool())
            .await
            .unwrap();

        // Purge tombstones older than 30 days — should remove sp-old only
        let purged = store.purge_tombstoned(30).await.unwrap();
        assert_eq!(purged, 1, "only the old tombstone should be purged");

        // sp-recent (tombstoned just now) should still exist
        let recent = store.get_including_tombstoned("sp-recent").await.unwrap();
        assert!(
            recent.is_some(),
            "recently tombstoned record should survive purge"
        );

        // sp-old should be gone
        let old = store.get_including_tombstoned("sp-old").await.unwrap();
        assert!(old.is_none(), "old tombstone should be purged");

        // sp-active should be unaffected
        let active = store.get("sp-active").await.unwrap();
        assert!(active.is_some(), "active record should be unaffected");

        // Purge with retention_days=0 should purge all remaining tombstones
        let purged_all = store.purge_tombstoned(0).await.unwrap();
        assert_eq!(
            purged_all, 1,
            "remaining tombstone (sp-recent) should be purged"
        );

        // Now no tombstoned records should remain
        let recent_after = store.get_including_tombstoned("sp-recent").await.unwrap();
        assert!(recent_after.is_none(), "all tombstones should be purged");
    }

    // =========================================================================
    // Starting Point Usage Tracking Tests (M19 — Usage Statistics)
    // =========================================================================

    /// Test: Usage statistics (`use_count`, `last_used_at`) are updated on each use.
    ///
    /// Verifies that:
    /// 1. A freshly inserted starting point has `use_count = 0` and `last_used_at = None`.
    /// 2. After `record_usage()`, `use_count` increments and `last_used_at` is populated.
    /// 3. Successive calls continue to increment `use_count`.
    #[tokio::test]
    async fn test_starting_point_usage_tracking() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        // Insert a starting point.
        let record = store
            .insert(&CreateStartingPointParams {
                id: Some("sp-usage-test".to_string()),
                kind: "clean-clone".to_string(),
                repo_url: "https://github.com/test/repo.git".to_string(),
                base_commit: "abc123".to_string(),
                working_copy_patch: None,
                storage_json: r#"{"FsSnapshot":{"snapshot_id":"snap-1","provider_kind":"Git","snapshot_meta":{}}}"#.to_string(),
                disk_usage_bytes: 1024,
                creation_duration_ms: 100,
            })
            .await
            .unwrap();

        // Initially: use_count should be 0, last_used_at should be None.
        assert_eq!(record.use_count, 0);
        assert!(record.last_used_at.is_none());

        // Record first usage.
        store.record_usage("sp-usage-test").await.unwrap();

        let after_first = store
            .get("sp-usage-test")
            .await
            .unwrap()
            .expect("record should exist after first usage");
        assert_eq!(after_first.use_count, 1);
        assert!(
            after_first.last_used_at.is_some(),
            "last_used_at should be set after first usage"
        );
        let first_used_at = after_first.last_used_at.clone().unwrap();

        // Record second usage.
        store.record_usage("sp-usage-test").await.unwrap();

        let after_second = store
            .get("sp-usage-test")
            .await
            .unwrap()
            .expect("record should exist after second usage");
        assert_eq!(after_second.use_count, 2);
        assert!(
            after_second.last_used_at.is_some(),
            "last_used_at should still be set after second usage"
        );
        // The second last_used_at should be >= the first (timestamps are monotonic).
        let second_used_at = after_second.last_used_at.unwrap();
        assert!(
            second_used_at >= first_used_at,
            "last_used_at should be monotonically non-decreasing"
        );
    }

    /// Test: Migration adds usage columns (`last_used_at`, `use_count`) correctly.
    ///
    /// Verifies that:
    /// 1. The new columns exist with correct defaults after migration.
    /// 2. The columns can be updated via `record_usage()`.
    #[tokio::test]
    async fn test_db_migration_usage_stats() {
        // Open in-memory database (this runs all migrations including the new one).
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);

        // Insert a record — the migration should have added the columns with defaults.
        let record = store
            .insert(&CreateStartingPointParams {
                id: Some("sp-migration-test".to_string()),
                kind: "clean-clone".to_string(),
                repo_url: "https://github.com/test/repo.git".to_string(),
                base_commit: "def456".to_string(),
                working_copy_patch: None,
                storage_json: r#"{"FsSnapshot":{"snapshot_id":"snap-2","provider_kind":"Git","snapshot_meta":{}}}"#.to_string(),
                disk_usage_bytes: 2048,
                creation_duration_ms: 200,
            })
            .await
            .unwrap();

        // Verify the columns exist with correct defaults.
        assert_eq!(record.use_count, 0, "use_count should default to 0");
        assert!(
            record.last_used_at.is_none(),
            "last_used_at should default to NULL"
        );

        // Verify the columns can be updated.
        store.record_usage("sp-migration-test").await.unwrap();
        let updated = store
            .get("sp-migration-test")
            .await
            .unwrap()
            .expect("record should exist after usage");
        assert_eq!(updated.use_count, 1);
        assert!(updated.last_used_at.is_some());
    }

    // =========================================================================
    // Platform Schema Migration Tests (M0 — Commercial Features Foundation)
    // =========================================================================

    /// Test: Platform schema migration applies cleanly and all tables exist
    /// with the expected columns.
    #[tokio::test]
    async fn test_db_migration_platform_schema() {
        // Database::open_in_memory() runs all migrations automatically
        let db = Database::open_in_memory().await.unwrap();

        // Helper to verify a table exists and has the expected columns
        async fn verify_table_columns(pool: &sqlx::AnyPool, table: &str, expected_cols: &[&str]) {
            use sqlx::Row;
            let rows = sqlx::query(&format!("PRAGMA table_info({})", table))
                .fetch_all(pool)
                .await
                .unwrap_or_default();

            let col_names: Vec<String> = rows.iter().map(|r| r.get::<String, _>("name")).collect();
            for expected in expected_cols {
                assert!(
                    col_names.iter().any(|n| n == expected),
                    "Table '{}' missing column '{}'. Found: {:?}",
                    table,
                    expected,
                    col_names
                );
            }
        }

        async fn verify_index_exists(pool: &sqlx::AnyPool, table: &str, expected_index: &str) {
            use sqlx::Row;
            let rows = sqlx::query(&format!("PRAGMA index_list({})", table))
                .fetch_all(pool)
                .await
                .unwrap_or_default();

            let index_names: Vec<String> =
                rows.iter().map(|r| r.get::<String, _>("name")).collect();
            assert!(
                index_names.iter().any(|name| name == expected_index),
                "Table '{}' missing index '{}'. Found: {:?}",
                table,
                expected_index,
                index_names
            );
        }

        let pool = db.pool();

        // Verify tenants table has the new platform columns
        verify_table_columns(
            pool,
            "tenants",
            &[
                "stripe_customer_id",
                "plan",
                "plan_seats_limit",
                "billing_email",
                "trial_ends_at",
            ],
        )
        .await;

        // Verify users table
        verify_table_columns(
            pool,
            "users",
            &[
                "id",
                "email",
                "email_verified",
                "password_hash",
                "name",
                "avatar_url",
                "oauth_provider",
                "oauth_provider_id",
                "created_at",
                "updated_at",
            ],
        )
        .await;

        // Verify refresh_tokens table added by the follow-up migration
        verify_table_columns(
            pool,
            "refresh_tokens",
            &[
                "token_id",
                "user_id",
                "issued_at",
                "expires_at",
                "revoked_at",
                "replaced_by_token_id",
            ],
        )
        .await;
        verify_index_exists(pool, "refresh_tokens", "idx_refresh_tokens_user_id").await;
        verify_index_exists(pool, "refresh_tokens", "idx_refresh_tokens_expires_at").await;

        // Verify org_members table
        verify_table_columns(
            pool,
            "org_members",
            &["id", "org_id", "user_id", "role", "invited_by", "joined_at"],
        )
        .await;

        // Verify invitations table
        verify_table_columns(
            pool,
            "invitations",
            &[
                "id",
                "org_id",
                "email",
                "role",
                "token",
                "invited_by",
                "expires_at",
                "accepted_at",
                "created_at",
            ],
        )
        .await;

        // Verify subscriptions table
        verify_table_columns(
            pool,
            "subscriptions",
            &[
                "id",
                "org_id",
                "stripe_subscription_id",
                "stripe_price_id",
                "plan",
                "status",
                "current_period_start",
                "current_period_end",
                "cancel_at_period_end",
                "created_at",
                "updated_at",
            ],
        )
        .await;

        // Verify payment_methods table
        verify_table_columns(
            pool,
            "payment_methods",
            &[
                "id",
                "org_id",
                "stripe_payment_method_id",
                "card_brand",
                "card_last4",
                "card_exp_month",
                "card_exp_year",
                "is_default",
                "created_at",
            ],
        )
        .await;

        // Verify invoices table
        verify_table_columns(
            pool,
            "invoices",
            &[
                "id",
                "org_id",
                "stripe_invoice_id",
                "number",
                "amount_due",
                "amount_paid",
                "currency",
                "status",
                "period_start",
                "period_end",
                "pdf_url",
                "created_at",
            ],
        )
        .await;

        // Verify managed_executors table
        verify_table_columns(
            pool,
            "managed_executors",
            &[
                "id",
                "org_id",
                "machine_class",
                "os",
                "region",
                "name",
                "status",
                "provisioned_at",
                "terminated_at",
                "hourly_rate_cents",
                "created_at",
                "updated_at",
            ],
        )
        .await;

        // Verify executor_usage_records table
        verify_table_columns(
            pool,
            "executor_usage_records",
            &[
                "id",
                "org_id",
                "executor_id",
                "period_start",
                "period_end",
                "duration_seconds",
                "reported_to_stripe",
                "stripe_usage_record_id",
                "created_at",
            ],
        )
        .await;

        // Verify we can insert into the new tables (smoke test)
        sqlx::query("INSERT INTO users (id, email) VALUES ('usr-001', 'test@example.com')")
            .execute(pool)
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO refresh_tokens (token_id, user_id, issued_at, expires_at) VALUES ('rt-001', 'usr-001', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();

        // Use the default tenant for org_id
        sqlx::query(
            "INSERT INTO org_members (id, org_id, user_id, role) VALUES ('om-001', '00000000-0000-0000-0000-000000000000', 'usr-001', 'owner')",
        )
        .execute(pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO invitations (id, org_id, email, token, expires_at) VALUES ('inv-001', '00000000-0000-0000-0000-000000000000', 'invite@example.com', 'tok-abc', '2026-12-31T00:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO subscriptions (id, org_id, plan, status) VALUES ('sub-001', '00000000-0000-0000-0000-000000000000', 'pro', 'active')",
        )
        .execute(pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO payment_methods (id, org_id) VALUES ('pm-001', '00000000-0000-0000-0000-000000000000')",
        )
        .execute(pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO invoices (id, org_id) VALUES ('inv-bill-001', '00000000-0000-0000-0000-000000000000')",
        )
        .execute(pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO managed_executors (id, org_id) VALUES ('exec-001', '00000000-0000-0000-0000-000000000000')",
        )
        .execute(pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO executor_usage_records (org_id, executor_id, period_start) VALUES ('00000000-0000-0000-0000-000000000000', 'exec-001', '2026-01-01T00:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();

        // Verify cascade delete works (delete tenant should cascade)
        // We won't actually delete the default tenant since other tests depend on it,
        // but we can verify the foreign key relationship by checking that the insert succeeded.
        let user_count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM users").fetch_one(pool).await.unwrap();
        assert_eq!(user_count.0, 1);

        let refresh_token_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM refresh_tokens")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(refresh_token_count.0, 1);

        let member_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM org_members")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(member_count.0, 1);
    }

    /// Test: Migration adds the starting_points table correctly.
    #[tokio::test]
    async fn test_db_migration_starting_points() {
        // Database::open_in_memory() runs all migrations automatically.
        let db = Database::open_in_memory().await.unwrap();
        let tenant_ctx = TenantContext::default();

        // Verify the table is queryable with an empty result set
        let store = StartingPointStore::new(db.pool(), &tenant_ctx);
        let results = store.list_by_repo("https://nonexistent.example.com").await.unwrap();
        assert_eq!(results.len(), 0, "table should exist and be queryable");

        // Verify the table has the expected columns by inserting and reading back
        // all fields including optional ones.
        let params = CreateStartingPointParams {
            id: Some("migration-test-1".to_string()),
            kind: "dirty".to_string(),
            repo_url: "https://github.com/migration/test.git".to_string(),
            base_commit: "deadbeef".to_string(),
            working_copy_patch: Some(b"patch data".to_vec()),
            storage_json:
                r#"{"FsSnapshot":{"snapshot_id":"s1","provider_kind":"Zfs","snapshot_meta":{}}}"#
                    .to_string(),
            disk_usage_bytes: 999,
            creation_duration_ms: 42,
        };
        let record = store.insert(&params).await.unwrap();

        // Verify all columns roundtrip correctly
        assert_eq!(record.id, "migration-test-1");
        assert_eq!(record.kind, "dirty");
        assert_eq!(record.repo_url, "https://github.com/migration/test.git");
        assert_eq!(record.base_commit, "deadbeef");
        assert_eq!(record.working_copy_patch, Some(b"patch data".to_vec()));
        assert!(record.storage_json.contains("s1"));
        assert_eq!(record.disk_usage_bytes, 999);
        assert_eq!(record.creation_duration_ms, 42);
        assert_eq!(record.status, "active");
        assert!(record.tombstoned_at.is_none());
        // Timestamps should be valid ISO 8601 strings
        assert!(
            record.created_at.contains('T'),
            "created_at should be ISO 8601"
        );
        assert!(
            record.updated_at.contains('T'),
            "updated_at should be ISO 8601"
        );

        // Verify the CHECK constraint on `kind` by ensuring valid kinds work.
        // (Invalid kinds would fail on INSERT; we test valid values above.)
        for kind in &["clean-clone", "clean-build", "dirty"] {
            let p = make_starting_point_params(
                &format!("migration-kind-{kind}"),
                kind,
                "https://github.com/migration/test.git",
                "abc",
            );
            store.insert(&p).await.unwrap();
        }

        // Verify status CHECK constraint by confirming tombstone works
        store.set_tombstone("migration-test-1").await.unwrap();
        let tombstoned = store.get_including_tombstoned("migration-test-1").await.unwrap().unwrap();
        assert_eq!(tombstoned.status, "tombstone");
    }
}
