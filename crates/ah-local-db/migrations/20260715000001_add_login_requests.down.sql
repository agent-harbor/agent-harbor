-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_login_requests_expires_at;
DROP INDEX IF EXISTS idx_login_requests_session_id;
DROP INDEX IF EXISTS idx_login_requests_task_id;
DROP INDEX IF EXISTS idx_login_requests_status;
DROP INDEX IF EXISTS idx_login_requests_tenant;
DROP TABLE IF EXISTS login_requests;
