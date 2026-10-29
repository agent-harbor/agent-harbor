-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Refuse to roll back while a session-scoped identity is live: without its
-- scope it would read as an organization pool executor and could be placed
-- other members' work. Revoke or let those SVIDs expire first. SQLite has no
-- procedural RAISE outside a trigger, so the guard is a CHECK that a live
-- session-scoped identity violates.
CREATE TEMP TABLE issued_svids_session_scope_down_guard (
    live_session_identities INTEGER NOT NULL CHECK (live_session_identities = 0)
);
INSERT INTO issued_svids_session_scope_down_guard (live_session_identities)
    SELECT COUNT(*) FROM issued_svids WHERE scope = 'session' AND revoked_at IS NULL;
DROP TABLE issued_svids_session_scope_down_guard;

DROP INDEX idx_issued_svids_session;
ALTER TABLE issued_svids DROP COLUMN lease_id;
ALTER TABLE issued_svids DROP COLUMN session_id;
ALTER TABLE issued_svids DROP COLUMN scope;
