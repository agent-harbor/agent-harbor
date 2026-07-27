-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Interactive-Login-Requests M0 (PostgreSQL flavour): durable LoginRequest
-- record + status lifecycle mirroring feedback_requests. See the SQLite copy in
-- `migrations/20260715000001_add_login_requests.up.sql` for the full rationale.

CREATE TABLE IF NOT EXISTS login_requests (
    id SERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    provider TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    task_id TEXT,
    session_id TEXT,
    owner TEXT,
    surface TEXT,
    profile_path TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_login_requests_tenant ON login_requests(tenant_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_status ON login_requests(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_login_requests_task_id ON login_requests(tenant_id, task_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_session_id ON login_requests(tenant_id, session_id);
CREATE INDEX IF NOT EXISTS idx_login_requests_expires_at ON login_requests(expires_at)
    WHERE status = 'pending' AND expires_at IS NOT NULL;
