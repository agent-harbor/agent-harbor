// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database schema definitions and constants.
//!
//! This module defines table and column name constants used throughout
//! the database layer. These constants help ensure consistency and
//! make schema changes easier to track.

/// Current schema version.
///
/// This is updated whenever a new migration is added.
/// Version 8: Created proper Tasks table as first-class user entity, made feedback task-centric.
/// Version 9: Added audit_events table for sandbox filesystem access audit logging.
/// Version 10: Added repository_catalog and repository_metadata tables.
/// Version 11: Added repository_id to drafts table.
/// Version 12: Added branch_catalog table for branch metadata storage.
/// Version 13: Added session DAG and snapshot-backed branch fork metadata.
/// Version 14: Added recordings_index table for Dev-VM-Sessions M3 AHR streaming.
/// Version 15: Added vm_provisioning_attempts + vm_lifecycle_events tables
///             for Cloud-VM-Adapters CV14 (lifecycle persistence + crash recovery).
/// Version 16: Added cloud_image_intents table for tenant-scoped cloud image
///             create/delete reconciliation.
/// Version 17: Added durable session supervision obligations, recovery attempts,
///             continuation operations, and executor-session assignments.
/// Version 18: Versioned tenant/session effect namespaces without re-keying old effects.
pub const SCHEMA_VERSION: u32 = 18;

// Table names
pub const TABLE_SCHEMA_MIGRATIONS: &str = "schema_migrations";
pub const TABLE_REPOS: &str = "repos";
pub const TABLE_WORKSPACES: &str = "workspaces";
pub const TABLE_AGENTS: &str = "agents";
pub const TABLE_RUNTIMES: &str = "runtimes";
pub const TABLE_SESSIONS: &str = "sessions";
pub const TABLE_TASKS: &str = "tasks";
pub const TABLE_TASK_LAUNCH_PARAMS: &str = "task_launch_params";
pub const TABLE_EVENTS: &str = "events";
pub const TABLE_FS_SNAPSHOTS: &str = "fs_snapshots";
pub const TABLE_KV: &str = "kv";
pub const TABLE_FEEDBACK_REQUESTS: &str = "feedback_requests";
pub const TABLE_AUDIT_EVENTS: &str = "audit_events";
pub const TABLE_REPOSITORY_CATALOG: &str = "repository_catalog";
pub const TABLE_REPOSITORY_METADATA: &str = "repository_metadata";
pub const TABLE_BRANCH_CATALOG: &str = "branch_catalog";
pub const TABLE_RECORDINGS_INDEX: &str = "recordings_index";
pub const TABLE_VM_PROVISIONING_ATTEMPTS: &str = "vm_provisioning_attempts";
pub const TABLE_VM_LIFECYCLE_EVENTS: &str = "vm_lifecycle_events";
pub const TABLE_SESSION_OBLIGATIONS: &str = "session_obligations";
pub const TABLE_SESSION_RECOVERY_ATTEMPTS: &str = "session_recovery_attempts";
pub const TABLE_SESSION_CONTINUATION_OPERATIONS: &str = "session_continuation_operations";
pub const TABLE_EXECUTOR_SESSION_ASSIGNMENTS: &str = "executor_session_assignments";

// Column names for repos table
pub mod repos {
    pub const ID: &str = "id";
    pub const VCS: &str = "vcs";
    pub const ROOT_PATH: &str = "root_path";
    pub const REMOTE_URL: &str = "remote_url";
    pub const DEFAULT_BRANCH: &str = "default_branch";
    pub const CREATED_AT: &str = "created_at";
}

// Column names for workspaces table
pub mod workspaces {
    pub const ID: &str = "id";
    pub const NAME: &str = "name";
    pub const EXTERNAL_ID: &str = "external_id";
    pub const CREATED_AT: &str = "created_at";
}

// Column names for agents table
pub mod agents {
    pub const ID: &str = "id";
    pub const NAME: &str = "name";
    pub const VERSION: &str = "version";
    pub const METADATA: &str = "metadata";
}

// Column names for runtimes table
pub mod runtimes {
    pub const ID: &str = "id";
    pub const TYPE: &str = "type";
    pub const DEVCONTAINER_PATH: &str = "devcontainer_path";
    pub const METADATA: &str = "metadata";
}

// Column names for sessions table
pub mod sessions {
    pub const ID: &str = "id";
    /// Reference to parent Task (nullable for backwards compatibility)
    pub const TASK_ID: &str = "task_id";
    pub const REPO_ID: &str = "repo_id";
    pub const WORKSPACE_ID: &str = "workspace_id";
    pub const AGENT_ID: &str = "agent_id";
    pub const RUNTIME_ID: &str = "runtime_id";
    pub const MULTIPLEXER_KIND: &str = "multiplexer_kind";
    pub const MUX_SESSION: &str = "mux_session";
    pub const MUX_WINDOW: &str = "mux_window";
    pub const PANE_LEFT: &str = "pane_left";
    pub const PANE_RIGHT: &str = "pane_right";
    pub const PID_AGENT: &str = "pid_agent";
    pub const STATUS: &str = "status";
    pub const LOG_PATH: &str = "log_path";
    pub const WORKSPACE_PATH: &str = "workspace_path";
    pub const STARTED_AT: &str = "started_at";
    pub const ENDED_AT: &str = "ended_at";
    pub const AGENT_CONFIG: &str = "agent_config";
    pub const RUNTIME_CONFIG: &str = "runtime_config";
    pub const STARTING_POINT_SELECTION_KIND: &str = "starting_point_selection_kind";
    pub const STARTING_POINT_ARTIFACT_IDENTITY: &str = "starting_point_artifact_identity";
    pub const STARTING_POINT_FALLBACK_REASON: &str = "starting_point_fallback_reason";
    /// User-set priority (`urgent`/`high`/`normal`/`low`, default `normal`).
    pub const PRIORITY: &str = "priority";
    /// The front-end the session was started from (`cli`, `ah-lite`,
    /// `webui`, `tui`, `manager`, an extension's id; default `unknown`).
    pub const ORIGIN_FRONT_END: &str = "origin_front_end";
}

// Column names for tasks table - first-class user entity
/// Tasks are the user's unit of work. A task corresponds to the user's original
/// request and can contain multiple sessions.
pub mod tasks {
    /// Unique task identifier (UUID format)
    pub const ID: &str = "id";
    /// User's original prompt/request
    pub const PROMPT: &str = "prompt";
    /// Path to workspace directory for this task
    pub const WORKSPACE_PATH: &str = "workspace_path";
    /// Task status: pending, running, paused, completed, failed, cancelled
    pub const STATUS: &str = "status";
    pub const CREATED_AT: &str = "created_at";
    pub const UPDATED_AT: &str = "updated_at";
}

// Column names for task_launch_params table (legacy - tracks launch parameters)
pub mod task_launch_params {
    pub const ID: &str = "id";
    pub const SESSION_ID: &str = "session_id";
    pub const PROMPT: &str = "prompt";
    pub const BRANCH: &str = "branch";
    pub const DELIVERY: &str = "delivery";
    pub const INSTANCES: &str = "instances";
    pub const LABELS: &str = "labels";
    pub const BROWSER_AUTOMATION: &str = "browser_automation";
    pub const BROWSER_PROFILE: &str = "browser_profile";
    pub const CHATGPT_USERNAME: &str = "chatgpt_username";
    pub const CODEX_WORKSPACE: &str = "codex_workspace";
}

// Column names for events table
pub mod events {
    pub const ID: &str = "id";
    pub const SESSION_ID: &str = "session_id";
    pub const TS: &str = "ts";
    pub const TYPE: &str = "type";
    pub const DATA: &str = "data";
}

// Column names for fs_snapshots table
pub mod fs_snapshots {
    pub const ID: &str = "id";
    pub const SESSION_ID: &str = "session_id";
    pub const TS: &str = "ts";
    pub const PROVIDER: &str = "provider";
    pub const REF: &str = "ref";
    pub const PATH: &str = "path";
    pub const PARENT_ID: &str = "parent_id";
    pub const METADATA: &str = "metadata";
}

// Column names for kv table
pub mod kv {
    pub const SCOPE: &str = "scope";
    pub const K: &str = "k";
    pub const V: &str = "v";
}

// Column names for feedback_requests table
/// Feedback requests table - asynchronous human feedback during task execution.
/// Feedback is task-centric: it belongs to tasks, not sessions.
pub mod feedback_requests {
    pub const ID: &str = "id";
    /// Reference to the parent Task (required - feedback belongs to tasks)
    pub const TASK_ID: &str = "task_id";
    /// Type of feedback: question, options, confirmation, information
    pub const FEEDBACK_TYPE: &str = "feedback_type";
    /// The question or message to present to the user
    pub const QUESTION: &str = "question";
    /// JSON array of options (for feedback_type = 'options')
    pub const OPTIONS: &str = "options";
    /// JSON array of rich media or external resources attached to the request
    pub const ATTACHMENTS: &str = "attachments";
    /// JSON object containing agent-supplied structured context
    pub const CONTEXT: &str = "context";
    /// Optional session that created the request
    pub const SESSION_ID: &str = "session_id";
    /// Path to directory containing HTML content
    pub const CONTENT_DIR: &str = "content_dir";
    /// Human-friendly timeout metadata supplied by the agent
    pub const TIMEOUT: &str = "timeout";
    /// Status: pending, answered, expired, withdrawn
    pub const STATUS: &str = "status";
    /// User's response (JSON value)
    pub const RESPONSE: &str = "response";
    /// Optional user comment submitted with the response
    pub const RESPONSE_COMMENT: &str = "response_comment";
    pub const CREATED_AT: &str = "created_at";
    pub const UPDATED_AT: &str = "updated_at";
    /// Optional expiration timestamp
    pub const EXPIRES_AT: &str = "expires_at";
}

// Column names for recordings_index table.
//
// Tracks per-session AHR recording state for the Dev-VM-Sessions M3
// streaming endpoints (`POST /api/v1/sessions/{id}/recording/append`
// and `.../finalize`). The row IS the index entry for a finalized
// recording (replaces the legacy `events.finalized` sidecar) and the
// canonical home for the server-side high-water-mark used by the
// idempotent diff-recovery contract.
pub mod recordings_index {
    /// Session id (UUID); primary key.
    pub const SESSION_ID: &str = "session_id";
    /// Absolute (or recordings_dir-relative) path to the `events.ahr`
    /// file the server is appending to for this session.
    pub const EVENTS_AHR_PATH: &str = "events_ahr_path";
    /// Server-side high-water-mark — the max `event_idx` that has been
    /// durably appended for this session. Used to filter incoming
    /// retransmits so re-posts at the same offset are idempotent.
    pub const ACKNOWLEDGED_SEQ: &str = "acknowledged_seq";
    /// 0 = recording still accepting appends; 1 = finalized and any
    /// further append yields 409.
    pub const FINALIZED: &str = "finalized";
    /// `final_event_seq` reported by the daemon at finalize time
    /// (must equal `acknowledged_seq`); NULL until finalize succeeds.
    pub const FINAL_EVENT_SEQ: &str = "final_event_seq";
    /// RFC-3339 timestamp the finalize succeeded at; NULL until
    /// finalize succeeds.
    pub const FINALIZED_AT: &str = "finalized_at";
}

// Column names for audit_events table
/// Audit events table - records sandbox filesystem access decisions.
/// Audit events can optionally be correlated with a session via session_id,
/// but this is NOT a foreign key because sandbox sessions may not have
/// corresponding database session records (the sandbox operates independently).
pub mod audit_events {
    pub const ID: &str = "id";
    /// Correlation ID for grouping events (NOT a foreign key)
    pub const SESSION_ID: &str = "session_id";
    /// Unix timestamp when the event occurred
    pub const TIMESTAMP: &str = "timestamp";
    /// Event type (e.g., "fs_access_decision")
    pub const EVENT_TYPE: &str = "event_type";
    /// Filesystem path that was accessed
    pub const PATH: &str = "path";
    /// Operation type (read, write, execute, etc.)
    pub const OPERATION: &str = "operation";
    /// Process ID that made the request
    pub const PID: &str = "pid";
    /// Whether the access was allowed
    pub const ALLOWED: &str = "allowed";
    /// Reason for denial (if denied)
    pub const REASON: &str = "reason";
    /// Additional details as JSON
    pub const DETAILS: &str = "details";
    /// ISO 8601 timestamp when the record was created
    pub const CREATED_AT: &str = "created_at";
}
