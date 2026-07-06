-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Interactive Login Requests table (M0: LoginRequest Record + REST Resource).
-- PostgreSQL-flavoured copy; see the SQLite migration for full rationale.

CREATE TABLE IF NOT EXISTS login_requests (
    id          BIGSERIAL PRIMARY KEY,
    tenant_id   TEXT      NOT NULL,
    provider    TEXT      NOT NULL,
    task_id     TEXT,
    session_id  TEXT,
    profile_path TEXT     NOT NULL,
    status      TEXT      NOT NULL DEFAULT 'pending',
    created_at  TEXT      NOT NULL DEFAULT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'),
    updated_at  TEXT      NOT NULL DEFAULT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'),
    expires_at  TEXT
);

CREATE INDEX IF NOT EXISTS idx_login_requests_tenant_id ON login_requests(tenant_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_status ON login_requests(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_login_requests_task_id ON login_requests(tenant_id, task_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_session_id ON login_requests(tenant_id, session_id);
