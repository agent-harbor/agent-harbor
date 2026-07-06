-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Interactive Login Requests table (M0: LoginRequest Record + REST Resource).
--
-- Login requests are top-level, tenant-scoped records that represent interactive
-- login attempts initiated by an agent. They are not bound to a specific task or
-- session — either field is optional.
--
-- Status lifecycle: pending → completed | expired | withdrawn
-- Terminal states (completed, expired, withdrawn) are final and reject further
-- transitions.

CREATE TABLE IF NOT EXISTS login_requests (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id   TEXT    NOT NULL,
    provider    TEXT    NOT NULL,
    task_id     TEXT,
    session_id  TEXT,
    profile_path TEXT   NOT NULL,
    status      TEXT    NOT NULL DEFAULT 'pending',
    created_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    expires_at  TEXT
);

CREATE INDEX IF NOT EXISTS idx_login_requests_tenant_id ON login_requests(tenant_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_status ON login_requests(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_login_requests_task_id ON login_requests(tenant_id, task_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_session_id ON login_requests(tenant_id, session_id);
