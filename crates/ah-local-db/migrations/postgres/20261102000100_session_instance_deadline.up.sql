-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Executor-Enrollment.md §3.1.1 "The phased plan",
-- K2, owner decision D5).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the grants are table-level and
-- unchanged. On `issued_svids` (class G) the request login inserts the new
-- column with the row (SELECT, INSERT) and may still update only
-- `revoked_at`; the gateway login reads it. On `instance_leases` (class P) the
-- request login keeps SELECT, INSERT and UPDATE, so the orchestrator's signed
-- lease statements read and write `expires_at` like any other column.

ALTER TABLE issued_svids
    ADD COLUMN session_deadline bigint,
    ADD CONSTRAINT issued_svids_session_deadline_check
        CHECK (session_deadline IS NULL OR scope = 'session');

ALTER TABLE instance_leases ADD COLUMN expires_at text;
