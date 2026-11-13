-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Interactive-Login-Requests.md § Approval requests).
-- The table keeps its forced tenant isolation and its grants: only columns
-- are added.

ALTER TABLE login_requests ADD COLUMN kind text DEFAULT 'login' NOT NULL;
ALTER TABLE login_requests ADD COLUMN approval text;

CREATE INDEX idx_login_requests_kind ON login_requests(org_id, kind, status);
