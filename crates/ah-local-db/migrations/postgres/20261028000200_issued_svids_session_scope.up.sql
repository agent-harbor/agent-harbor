-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Executor-Enrollment.md §3.1.1 "Identity domains").
--
-- Hosted posture (Hosted-Tenant-Isolation.md, `issued_svids`, class G): the
-- grants are table-level and unchanged. The request login inserts the new
-- columns with the row (SELECT, INSERT) and may still update only
-- `revoked_at`; the gateway login reads them.

ALTER TABLE issued_svids
    ADD COLUMN scope text NOT NULL DEFAULT 'executor',
    ADD COLUMN session_id text,
    ADD COLUMN lease_id text,
    ADD CONSTRAINT issued_svids_scope_check CHECK (scope IN ('executor', 'session')),
    ADD CONSTRAINT issued_svids_session_scope_check
        CHECK (scope <> 'session' OR session_id IS NOT NULL);
CREATE INDEX idx_issued_svids_session ON issued_svids USING btree (tenant, session_id);
