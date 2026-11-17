-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The one permitted replacement of a session obligation's launch capsule
-- (specs/Agent-Session-Supervision.md section 3.1, rule 7).
--
-- A launch that allocates its own workspace commits its obligation, naming the
-- branch, before the workspace exists, with a provisional capsule
-- (`policySettings.workspaceBinding` = 'provisional'); the final capsule that
-- names the realized working directory replaces it once. The capsule stays
-- immutable otherwise, and from the moment an allocation or launch fence or a
-- payload pin exists even a provisional capsule is: the replacement is allowed
-- only for a progressing, `planned` obligation without fences or pins, only to
-- a capsule that is not itself provisional, and never changes the payload
-- release authority or the start-effect root.
DROP TRIGGER trg_session_obligation_capsule_immutable;

CREATE TRIGGER trg_session_obligation_capsule_immutable
BEFORE UPDATE OF launch_capsule_revision, launch_capsule_json,
                 activation_payload_identity, payload_release_authority,
                 start_effect_root_id
ON session_obligations
FOR EACH ROW
WHEN (OLD.launch_capsule_revision IS NOT NEW.launch_capsule_revision
   OR OLD.launch_capsule_json IS NOT NEW.launch_capsule_json
   OR OLD.activation_payload_identity IS NOT NEW.activation_payload_identity
   OR OLD.payload_release_authority IS NOT NEW.payload_release_authority
   OR OLD.start_effect_root_id IS NOT NEW.start_effect_root_id)
  -- COALESCE: a capsule without the marker yields NULL, and NOT(NULL) would
  -- silently disable the trigger.
  AND NOT COALESCE(
       json_extract(OLD.launch_capsule_json, '$.policySettings.workspaceBinding') = 'provisional'
   AND OLD.desired_progress = 'progressing'
   AND OLD.start_phase = 'planned'
   AND OLD.allocation_fence_nonce IS NULL
   AND OLD.launch_fence_nonce IS NULL
   AND OLD.payload_pin_state IN ('unpinned', 'not_required')
   AND NEW.payload_release_authority IS OLD.payload_release_authority
   AND NEW.start_effect_root_id IS OLD.start_effect_root_id
   -- The replacement is itself no longer provisional, which is what makes
   -- the swap happen once.
   AND json_extract(NEW.launch_capsule_json, '$.policySettings.workspaceBinding')
       IS NOT 'provisional',
   0)
BEGIN
    SELECT RAISE(ABORT, 'session obligation launch capsule is immutable');
END;
