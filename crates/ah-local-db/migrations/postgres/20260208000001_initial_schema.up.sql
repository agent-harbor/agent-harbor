-- Initial schema migration for Agent Harbor (PostgreSQL)
-- This is the PostgreSQL equivalent of the SQLite schema, using native PostgreSQL types
-- and features for optimal performance in production deployments.
--
-- PostgreSQL 14+ recommended for improved partitioning and performance features.
-- See: https://www.postgresql.org/docs/14/release-14.html

-- Repositories known to the system (local path and/or remote URL)
CREATE TABLE IF NOT EXISTS repos (
    id SERIAL PRIMARY KEY,
    vcs TEXT NOT NULL,
    root_path TEXT,
    remote_url TEXT,
    default_branch TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(root_path),
    UNIQUE(remote_url)
);

-- Workspaces are named logical groupings
CREATE TABLE IF NOT EXISTS workspaces (
    id SERIAL PRIMARY KEY,
    name TEXT NOT NULL,
    external_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(name)
);

-- Agents catalog (type + version descriptor)
CREATE TABLE IF NOT EXISTS agents (
    id SERIAL PRIMARY KEY,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    metadata JSONB,
    UNIQUE(name, version)
);

-- Runtime definitions (devcontainer, local, disabled, etc.)
CREATE TABLE IF NOT EXISTS runtimes (
    id SERIAL PRIMARY KEY,
    type TEXT NOT NULL,
    devcontainer_path TEXT,
    metadata JSONB
);

-- Tasks: First-class user-facing entity representing the user's unit of work
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    prompt TEXT NOT NULL,
    workspace_path TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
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
    started_at TIMESTAMPTZ NOT NULL,
    ended_at TIMESTAMPTZ,
    agent_config JSONB,
    runtime_config JSONB
);

-- Task launch parameters (legacy, will be merged into tasks in future migration)
CREATE TABLE IF NOT EXISTS task_launch_params (
    id SERIAL PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    prompt TEXT NOT NULL,
    repo_url TEXT,
    branch TEXT,
    "commit" TEXT,
    delivery TEXT,
    instances INTEGER DEFAULT 1,
    labels TEXT,
    browser_automation BOOLEAN NOT NULL DEFAULT TRUE,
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
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Event log per session for diagnostics
CREATE TABLE IF NOT EXISTS events (
    id SERIAL PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ts TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    type TEXT NOT NULL,
    data JSONB
);

-- Filesystem snapshots associated with sessions (for Agent Time-Travel)
CREATE TABLE IF NOT EXISTS fs_snapshots (
    id SERIAL PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    ts TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    provider TEXT NOT NULL,
    ref TEXT,
    path TEXT,
    parent_id INTEGER REFERENCES fs_snapshots(id) ON DELETE SET NULL,
    metadata JSONB
);

-- Feedback requests associated with tasks
CREATE TABLE IF NOT EXISTS feedback_requests (
    id SERIAL PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    feedback_type TEXT NOT NULL DEFAULT 'question',
    question TEXT NOT NULL,
    options JSONB,
    content_dir TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    response JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ
);

-- Audit events for sandbox filesystem access decisions
CREATE TABLE IF NOT EXISTS audit_events (
    id SERIAL PRIMARY KEY,
    session_id TEXT,
    timestamp BIGINT NOT NULL,
    event_type TEXT NOT NULL,
    path TEXT NOT NULL,
    operation TEXT NOT NULL,
    pid INTEGER NOT NULL,
    allowed BOOLEAN NOT NULL,
    reason TEXT,
    details JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Key/value store (for small, fast lookups)
CREATE TABLE IF NOT EXISTS kv (
    scope TEXT NOT NULL,
    k TEXT NOT NULL,
    v TEXT,
    PRIMARY KEY (scope, k)
);

-- Indexes for performance
-- Note: PostgreSQL creates indexes automatically for PRIMARY KEY and UNIQUE constraints
CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_workspace_path ON tasks(workspace_path) WHERE workspace_path IS NOT NULL;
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
    WHERE allowed = FALSE;
