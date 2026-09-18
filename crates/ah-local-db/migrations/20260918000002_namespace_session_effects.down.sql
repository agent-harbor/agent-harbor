-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Fail atomically before erasing any version required to reconcile an effect.
CREATE TEMP TABLE session_effect_downgrade_guard (safe INTEGER CHECK (safe = 1));
INSERT INTO session_effect_downgrade_guard SELECT CASE WHEN
    EXISTS (SELECT 1 FROM session_obligations WHERE effect_identity_version <> 1)
    OR EXISTS (SELECT 1 FROM session_continuation_operations WHERE effect_identity_version <> 1)
    OR EXISTS (SELECT 1 FROM session_recovery_attempts WHERE effect_identity_version <> 1)
    THEN 0 ELSE 1 END;
DROP TABLE session_effect_downgrade_guard;
DROP TRIGGER trg_session_obligations_effect_version_immutable;
DROP TRIGGER trg_session_continuation_operations_effect_version_immutable;
DROP TRIGGER trg_session_recovery_attempts_effect_version_immutable;
ALTER TABLE session_obligations DROP COLUMN effect_identity_version;
ALTER TABLE session_continuation_operations DROP COLUMN effect_identity_version;
ALTER TABLE session_recovery_attempts DROP COLUMN effect_identity_version;
ALTER TABLE session_recovery_attempts DROP COLUMN provider_effect_id;
