-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261028000200_issued_svids_session_scope.
--
-- It refuses, and changes nothing, while a session-scoped identity is live:
-- without its scope such a row would read as an organization pool executor,
-- and placement could hand it other members' work. Revoke those SVIDs (or let
-- them expire and revoke them) first.
--
-- A converged hosted database forces row-level security on `issued_svids`,
-- the owner included, and the migration login matches none of its policies,
-- so an unqualified read would see no row and the guard would pass
-- vacuously. The guard therefore lifts FORCE for its own read and restores it
-- where it was set; the runner applies a migration in one transaction, so no
-- other session observes the relaxed state.

DO $ah_issued_svids_session_scope_down$
DECLARE
    svids_forced boolean;
    live_session_identities bigint;
BEGIN
    SELECT relforcerowsecurity INTO svids_forced
      FROM pg_catalog.pg_class WHERE oid = 'issued_svids'::regclass;
    ALTER TABLE issued_svids NO FORCE ROW LEVEL SECURITY;
    SELECT count(*) INTO live_session_identities
      FROM issued_svids WHERE scope = 'session' AND revoked_at IS NULL;
    IF svids_forced THEN
        ALTER TABLE issued_svids FORCE ROW LEVEL SECURITY;
    END IF;
    IF live_session_identities > 0 THEN
        RAISE EXCEPTION 'issued_svids holds % live session-scoped executor identities; '
            'revoke them before rolling back 20261028000200_issued_svids_session_scope',
            live_session_identities;
    END IF;
END
$ah_issued_svids_session_scope_down$;

DROP INDEX IF EXISTS idx_issued_svids_session;
ALTER TABLE issued_svids
    DROP CONSTRAINT IF EXISTS issued_svids_session_scope_check,
    DROP CONSTRAINT IF EXISTS issued_svids_scope_check,
    DROP COLUMN IF EXISTS lease_id,
    DROP COLUMN IF EXISTS session_id,
    DROP COLUMN IF EXISTS scope;
