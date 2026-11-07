-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Fleet-Session-Archive.md §3 "Session properties";
-- FSA10). `bigint`, the type the SQLite INTEGER value decodes to through the
-- `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): no grant or policy changes.
-- `sessions` keeps its forced tenant floor on `org_id`, the request role's
-- table-level privileges and the platform worker's `ah_worker_cross_org`
-- policy, which the session delivery worker inherits. Table-level privileges
-- and row policies cover a new column, so the request role writes the
-- generation in the registration's signed transaction and the worker reads
-- it as it read the imported marker.
--
-- Backfill: a converged hosted database forces row-level security on both
-- relations, the owner included, and the migration login matches none of
-- their policies. So the backfill lifts FORCE on both and restores it, where
-- it was set, within this statement, as 20261027000200_sessions_imported_marker
-- does; the runner applies a migration in one transaction, so no other
-- session observes the relaxed state.
--
-- The compatibility trigger is the SQLite pair in one BEFORE trigger: it
-- changes only the row being written, so it needs no privilege beyond the
-- writer's own. It reads `imported_sessions` only when an older build marks a
-- session `imported` (in that build's signed registration transaction, which
-- may read it), never on the worker's writes. SECURITY INVOKER, the default.

ALTER TABLE sessions ADD COLUMN recording_generation bigint
    CHECK (recording_generation IS NULL OR recording_generation >= 1);

DO $ah_sessions_recording_generation$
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

    UPDATE sessions SET recording_generation = COALESCE(
            (SELECT imported_sessions.recording_generation FROM imported_sessions
              WHERE imported_sessions.session_id = sessions.id),
            1)
     WHERE imported = 1;

    IF sessions_forced THEN
        ALTER TABLE sessions FORCE ROW LEVEL SECURITY;
    END IF;
    IF imported_forced THEN
        ALTER TABLE imported_sessions FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_sessions_recording_generation$;

CREATE FUNCTION sessions_recording_generation_compat() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.imported = 1 AND NEW.recording_generation IS NULL THEN
        NEW.recording_generation := COALESCE(
            (SELECT imported_sessions.recording_generation FROM imported_sessions
              WHERE imported_sessions.session_id = NEW.id),
            1);
    END IF;
    IF NEW.recording_generation IS NOT NULL AND NEW.imported = 0 THEN
        NEW.imported := 1;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER sessions_recording_generation_compat
    BEFORE INSERT OR UPDATE OF imported, recording_generation ON sessions
    FOR EACH ROW EXECUTE FUNCTION sessions_recording_generation_compat();
