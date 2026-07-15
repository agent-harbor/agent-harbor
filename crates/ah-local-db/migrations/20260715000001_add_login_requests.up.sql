-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Interactive-Login-Requests M0: the durable LoginRequest record, REST
-- resource, and Pending→Completed|Expired|Withdrawn status lifecycle
-- (Interactive-Login-Requests.md §"Lifecycle and data model"). A LoginRequest
-- turns a missing/expired provider session into a first-class, top-level,
-- resumable Inbox task, mirroring the feedback request record. It is a
-- top-level durable resource addressable WITHOUT a task or session, so a bare
-- `ah ask` can raise and block on one: task_id and session_id are both
-- nullable and unconstrained by foreign keys (unlike feedback, which is
-- task-centric). The status enum mirrors FeedbackStatus with `answered`
-- replaced by `completed`.
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!` against the
-- local single-node store; a PostgreSQL-flavoured copy is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS login_requests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Tenant scoping, consistent with feedback_requests (added by the
    -- multi-tenant migration for older tables; created inline here since this
    -- is a new table).
    tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    -- Target chat service (chatgpt / gemini / claude / ...).
    provider TEXT NOT NULL,
    -- Pending → Completed | Expired | Withdrawn.
    status TEXT NOT NULL DEFAULT 'pending',
    -- Optional owning task (absent for a bare `ah ask`); top-level resource, so
    -- no foreign-key coupling to tasks.
    task_id TEXT,
    -- Optional parked session to resume through Session::deliver.
    session_id TEXT,
    -- Identity permitted to drive the surface (placeholder in M0).
    owner TEXT,
    -- Surface descriptor (placeholder in M0; fleshed out in later milestones).
    surface TEXT,
    -- The managed automation profile the login must land in.
    profile_path TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    -- Set when the request reaches a terminal state.
    completed_at TEXT,
    -- Optional generous outer bound.
    expires_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_login_requests_tenant ON login_requests(tenant_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_status ON login_requests(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_login_requests_task_id ON login_requests(tenant_id, task_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_session_id ON login_requests(tenant_id, session_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_expires_at ON login_requests(expires_at)
    WHERE status = 'pending' AND expires_at IS NOT NULL;
