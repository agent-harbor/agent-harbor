-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Existing admissions retain their original provider identities across upgrade.
-- New code explicitly inserts version 2; the default preserves v1 identity labels.
-- Drain old writers before enabling v2: this is not mixed-version live safety.
ALTER TABLE session_obligations ADD COLUMN IF NOT EXISTS effect_identity_version BIGINT NOT NULL DEFAULT 1 CHECK (effect_identity_version > 0);
ALTER TABLE session_continuation_operations ADD COLUMN IF NOT EXISTS effect_identity_version BIGINT NOT NULL DEFAULT 1 CHECK (effect_identity_version > 0);
ALTER TABLE session_recovery_attempts ADD COLUMN IF NOT EXISTS effect_identity_version BIGINT NOT NULL DEFAULT 1 CHECK (effect_identity_version > 0);
ALTER TABLE session_recovery_attempts ADD COLUMN IF NOT EXISTS provider_effect_id TEXT;

CREATE OR REPLACE FUNCTION reject_session_effect_version_change() RETURNS TRIGGER
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.effect_identity_version <> OLD.effect_identity_version
       OR (to_jsonb(NEW)->'provider_effect_id') IS DISTINCT FROM (to_jsonb(OLD)->'provider_effect_id')
       OR (to_jsonb(NEW)->'effect_idempotency_key') IS DISTINCT FROM (to_jsonb(OLD)->'effect_idempotency_key')
       OR (to_jsonb(NEW)->'root_idempotency_key') IS DISTINCT FROM (to_jsonb(OLD)->'root_idempotency_key') THEN
        RAISE EXCEPTION 'session effect identity version is immutable';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_session_obligations_effect_version_immutable ON session_obligations;
CREATE TRIGGER trg_session_obligations_effect_version_immutable
BEFORE UPDATE OF effect_identity_version ON session_obligations
FOR EACH ROW EXECUTE FUNCTION reject_session_effect_version_change();
DROP TRIGGER IF EXISTS trg_session_continuation_operations_effect_version_immutable ON session_continuation_operations;
CREATE TRIGGER trg_session_continuation_operations_effect_version_immutable
BEFORE UPDATE OF effect_identity_version, root_idempotency_key ON session_continuation_operations
FOR EACH ROW EXECUTE FUNCTION reject_session_effect_version_change();
DROP TRIGGER IF EXISTS trg_session_recovery_attempts_effect_version_immutable ON session_recovery_attempts;
CREATE TRIGGER trg_session_recovery_attempts_effect_version_immutable
BEFORE UPDATE OF effect_identity_version, provider_effect_id, effect_idempotency_key ON session_recovery_attempts
FOR EACH ROW EXECUTE FUNCTION reject_session_effect_version_change();
