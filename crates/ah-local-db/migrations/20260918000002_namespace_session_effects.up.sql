-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Existing admissions retain their original provider identities across upgrade.
-- New code explicitly inserts version 2; the default preserves v1 identity labels.
-- Drain old writers before enabling v2: this is not mixed-version live safety.
ALTER TABLE session_obligations ADD COLUMN effect_identity_version INTEGER NOT NULL DEFAULT 1 CHECK (effect_identity_version > 0);
ALTER TABLE session_continuation_operations ADD COLUMN effect_identity_version INTEGER NOT NULL DEFAULT 1 CHECK (effect_identity_version > 0);
ALTER TABLE session_recovery_attempts ADD COLUMN effect_identity_version INTEGER NOT NULL DEFAULT 1 CHECK (effect_identity_version > 0);
ALTER TABLE session_recovery_attempts ADD COLUMN provider_effect_id TEXT;

CREATE TRIGGER IF NOT EXISTS trg_session_recovery_attempts_effect_version_immutable
BEFORE UPDATE OF effect_identity_version, provider_effect_id, effect_idempotency_key ON session_recovery_attempts
WHEN NEW.effect_identity_version <> OLD.effect_identity_version
  OR NEW.provider_effect_id IS NOT OLD.provider_effect_id
  OR NEW.effect_idempotency_key IS NOT OLD.effect_idempotency_key
BEGIN
    SELECT RAISE(ABORT, 'session effect identity version is immutable');
END;

CREATE TRIGGER IF NOT EXISTS trg_session_continuation_operations_effect_version_immutable
BEFORE UPDATE OF effect_identity_version, root_idempotency_key ON session_continuation_operations
WHEN NEW.effect_identity_version <> OLD.effect_identity_version
  OR NEW.root_idempotency_key IS NOT OLD.root_idempotency_key
BEGIN
    SELECT RAISE(ABORT, 'session effect identity version is immutable');
END;

CREATE TRIGGER IF NOT EXISTS trg_session_obligations_effect_version_immutable
BEFORE UPDATE OF effect_identity_version ON session_obligations
WHEN NEW.effect_identity_version <> OLD.effect_identity_version
BEGIN
    SELECT RAISE(ABORT, 'session effect identity version is immutable');
END;
