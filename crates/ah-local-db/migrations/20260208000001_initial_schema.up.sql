-- Initial schema migration for Agent Harbor
-- This maintains compatibility with the existing rusqlite schema (currently at version 9)
-- Tenant support (tenant_id columns) will be added in M2

-- Repositories known to the system (local path and/or remote URL)
CREATE TABLE IF NOT EXISTS repos (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    vcs TEXT NOT NULL,
    root_path TEXT,
    remote_url TEXT,
    default_branch TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(root_path),
    UNIQUE(remote_url)
);

-- Workspaces are named logical groupings
CREATE TABLE IF NOT EXISTS workspaces (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    external_id TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(name)
);

-- Agents catalog (type + version descriptor)
CREATE TABLE IF NOT EXISTS agents (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    metadata TEXT,
    UNIQUE(name, version)
);

-- Runtime definitions (devcontainer, local, disabled, etc.)
CREATE TABLE IF NOT EXISTS runtimes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    type TEXT NOT NULL,
    devcontainer_path TEXT,
    metadata TEXT
);

-- Tasks: First-class user-facing entity representing the user's unit of work
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    prompt TEXT NOT NULL,
    workspace_path TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Sessions: Agent execution sessions within a task
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    repo_id INTEGER REFERENCES repos(id),
    workspace_id INTEGER REFERENCES workspaces(id),
    agent_id INTEGER REFERENCES agents(id),
    runtime_id INTEGER REFERENCES runtimes(id),
    multiplexer_kind TEXT,
    mux_session TEXT,
    mux_window INTEGER,
    pane_left TEXT,
    pane_right TEXT,
    pid_agent INTEGER,
    status TEXT NOT NULL,
    log_path TEXT,
    workspace_path TEXT,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    agent_config TEXT,
    runtime_config TEXT
);

-- Task launch parameters (legacy, will be merged into tasks in future migration)
CREATE TABLE IF NOT EXISTS task_launch_params (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    prompt TEXT NOT NULL,
    repo_url TEXT,
    branch TEXT,
    "commit" TEXT,
    delivery TEXT,
    instances INTEGER DEFAULT 1,
    labels TEXT,
    browser_automation INTEGER NOT NULL DEFAULT 1,
    browser_profile TEXT,
    chatgpt_username TEXT,
    codex_workspace TEXT
);

-- Drafts: Draft tasks before execution
CREATE TABLE IF NOT EXISTS drafts (
    id TEXT PRIMARY KEY,
    description TEXT NOT NULL,
    repository TEXT NOT NULL,
    branch TEXT,
    models TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Event log per session for diagnostics
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ts TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    type TEXT NOT NULL,
    data TEXT
);

-- Filesystem snapshots associated with sessions (for Agent Time-Travel)
CREATE TABLE IF NOT EXISTS fs_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ts TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    provider TEXT NOT NULL,
    ref TEXT,
    path TEXT,
    parent_id INTEGER REFERENCES fs_snapshots(id) ON DELETE SET NULL,
    metadata TEXT
);

-- Feedback requests associated with tasks
CREATE TABLE IF NOT EXISTS feedback_requests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    feedback_type TEXT NOT NULL DEFAULT 'question',
    question TEXT NOT NULL,
    options TEXT,
    content_dir TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    response TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    expires_at TEXT
);

-- Audit events for sandbox filesystem access decisions
CREATE TABLE IF NOT EXISTS audit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT,
    timestamp INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    path TEXT NOT NULL,
    operation TEXT NOT NULL,
    pid INTEGER NOT NULL,
    allowed INTEGER NOT NULL,
    reason TEXT,
    details TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Key/value store (for small, fast lookups)
CREATE TABLE IF NOT EXISTS kv (
    scope TEXT NOT NULL,
    k TEXT NOT NULL,
    v TEXT,
    PRIMARY KEY (scope, k)
);

-- Indexes for performance
CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_workspace_path ON tasks(workspace_path);
CREATE INDEX IF NOT EXISTS idx_sessions_task_id ON sessions(task_id);
CREATE INDEX IF NOT EXISTS idx_events_session_ts ON events(session_id, ts);
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_session_ts ON fs_snapshots(session_id, ts);
CREATE INDEX IF NOT EXISTS idx_feedback_task_id ON feedback_requests(task_id);
CREATE INDEX IF NOT EXISTS idx_feedback_status ON feedback_requests(status);
CREATE INDEX IF NOT EXISTS idx_feedback_expires_at ON feedback_requests(expires_at)
    WHERE status = 'pending' AND expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_audit_events_session_id ON audit_events(session_id);
CREATE INDEX IF NOT EXISTS idx_audit_events_timestamp ON audit_events(timestamp);
CREATE INDEX IF NOT EXISTS idx_audit_events_path ON audit_events(path);
CREATE INDEX IF NOT EXISTS idx_audit_events_denied ON audit_events(allowed)
    WHERE allowed = 0;
