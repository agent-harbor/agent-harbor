-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Fleet-Session-Archive.md §3 "Sub-agents and forks";
-- FSA4). `bigint`, the type the SQLite INTEGER value decodes to through the
-- `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): no grant or policy changes.
-- `sessions` keeps its forced tenant floor on `org_id`, the request role's
-- table-level privileges and the platform worker's `ah_worker_cross_org`
-- policy, which the session delivery worker inherits. Table-level privileges
-- and row policies cover a new column, so the request role writes the marker
-- in the registration's signed transaction and the worker reads it without a
-- grant on the request-signed `imported_sessions`.
--
-- Backfill: a converged hosted database forces row-level security on both
-- relations, the owner included, and the migration login matches none of
-- their policies (nor may it evaluate the tenant policy's
-- `current_org_id()`). So the backfill lifts FORCE on both and restores it,
-- where it was set, within this statement, as
-- 20261001000001_executor_gateways_org_lease does; the runner applies a
-- migration in one transaction, so no other session observes the relaxed
-- state.

DO $ah_sessions_imported_marker$
DECLARE
    sessions_forced boolean;
    imported_forced boolean;
BEGIN
    SELECT relforcerowsecurity INTO sessions_forced
      FROM pg_catalog.pg_class WHERE oid = 'sessions'::regclass;
    SELECT relforcerowsecurity INTO imported_forced
      FROM pg_catalog.pg_class WHERE oid = 'imported_sessions'::regclass;
    ALTER TABLE sessions NO FORCE ROW LEVEL SECURITY;
    ALTER TABLE imported_sessions NO FORCE ROW LEVEL SECURITY;

    ALTER TABLE sessions
        ADD COLUMN imported bigint NOT NULL DEFAULT 0,
        ADD CONSTRAINT sessions_imported_check CHECK (imported IN (0, 1));
    UPDATE sessions SET imported = 1
     WHERE id IN (SELECT session_id FROM imported_sessions);

    IF sessions_forced THEN
        ALTER TABLE sessions FORCE ROW LEVEL SECURITY;
    END IF;
    IF imported_forced THEN
        ALTER TABLE imported_sessions FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_sessions_imported_marker$;
