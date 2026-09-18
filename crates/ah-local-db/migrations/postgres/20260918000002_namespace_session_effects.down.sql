-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Fail atomically before erasing any version required to reconcile an effect.
-- SQLx executes this entire migration in one transaction. Serialize the check
-- with ordinary admissions, not merely with other migration processes.
LOCK TABLE session_obligations, session_continuation_operations,
    session_recovery_attempts IN ACCESS EXCLUSIVE MODE;
-- An owner subject to FORCE RLS must refuse, not mistake filtered rows for an
-- empty ledger. This setting errors on filtering; it never bypasses a policy.
-- https://www.postgresql.org/docs/current/runtime-config-client.html#GUC-ROW-SECURITY
SET LOCAL row_security = off;
DO $$ BEGIN
    IF EXISTS (SELECT 1 FROM session_obligations WHERE effect_identity_version <> 1)
       OR EXISTS (SELECT 1 FROM session_continuation_operations WHERE effect_identity_version <> 1)
       OR EXISTS (SELECT 1 FROM session_recovery_attempts WHERE effect_identity_version <> 1) THEN
        RAISE EXCEPTION 'cannot downgrade persisted versioned session effects';
    END IF;
END $$;
DROP TRIGGER trg_session_obligations_effect_version_immutable ON session_obligations;
DROP TRIGGER trg_session_continuation_operations_effect_version_immutable ON session_continuation_operations;
DROP TRIGGER trg_session_recovery_attempts_effect_version_immutable ON session_recovery_attempts;
DROP FUNCTION reject_session_effect_version_change();
ALTER TABLE session_obligations DROP COLUMN effect_identity_version;
ALTER TABLE session_continuation_operations DROP COLUMN effect_identity_version;
ALTER TABLE session_recovery_attempts DROP COLUMN effect_identity_version;
ALTER TABLE session_recovery_attempts DROP COLUMN provider_effect_id;
