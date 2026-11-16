-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261114001000_session_obligation_provisional_capsule.

DROP TRIGGER trg_session_obligation_capsule_immutable;

CREATE TRIGGER trg_session_obligation_capsule_immutable
BEFORE UPDATE OF launch_capsule_revision, launch_capsule_json,
                 activation_payload_identity, payload_release_authority,
                 start_effect_root_id
ON session_obligations
FOR EACH ROW
WHEN OLD.launch_capsule_revision IS NOT NEW.launch_capsule_revision
  OR OLD.launch_capsule_json IS NOT NEW.launch_capsule_json
  OR OLD.activation_payload_identity IS NOT NEW.activation_payload_identity
  OR OLD.payload_release_authority IS NOT NEW.payload_release_authority
  OR OLD.start_effect_root_id IS NOT NEW.start_effect_root_id
BEGIN
    SELECT RAISE(ABORT, 'session obligation launch capsule is immutable');
END;
