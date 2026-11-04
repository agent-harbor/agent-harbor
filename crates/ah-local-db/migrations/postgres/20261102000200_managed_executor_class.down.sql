-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261102000200_managed_executor_class.
--
-- It refuses, and changes nothing, while a managed-class identity is live:
-- without its class such a row would read as a standard executor, and the
-- managed placement rules (Executor-Enrollment.md §3.1.1, D4 and D6) would
-- stop applying to it. Revoke those SVIDs (or let them expire and revoke
-- them) first.
--
-- A converged hosted database forces row-level security on `issued_svids`,
-- the owner included, and the migration login matches none of its policies,
-- so an unqualified read would see no row and the guard would pass
-- vacuously. The guard therefore lifts FORCE for its own read and restores it
-- where it was set; the runner applies a migration in one transaction, so no
-- other session observes the relaxed state.

DO $ah_issued_svids_managed_class_down$
DECLARE
    svids_forced boolean;
    live_managed_identities bigint;
BEGIN
    SELECT relforcerowsecurity INTO svids_forced
      FROM pg_catalog.pg_class WHERE oid = 'issued_svids'::regclass;
    ALTER TABLE issued_svids NO FORCE ROW LEVEL SECURITY;
    SELECT count(*) INTO live_managed_identities
      FROM issued_svids WHERE executor_class = 'managed' AND revoked_at IS NULL;
    IF svids_forced THEN
        ALTER TABLE issued_svids FORCE ROW LEVEL SECURITY;
    END IF;
    IF live_managed_identities > 0 THEN
        RAISE EXCEPTION 'issued_svids holds % live managed-class executor identities; '
            'revoke them before rolling back 20261102000200_managed_executor_class',
            live_managed_identities;
    END IF;
END
$ah_issued_svids_managed_class_down$;

ALTER TABLE issued_svids
    DROP CONSTRAINT IF EXISTS issued_svids_single_principal_check,
    DROP CONSTRAINT IF EXISTS issued_svids_managed_os_check,
    DROP CONSTRAINT IF EXISTS issued_svids_executor_class_check,
    DROP COLUMN IF EXISTS single_principal,
    DROP COLUMN IF EXISTS managed_os,
    DROP COLUMN IF EXISTS executor_class;
