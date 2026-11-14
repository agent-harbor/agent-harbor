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
CREATE OR REPLACE FUNCTION reject_session_obligation_capsule_mutation() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF OLD.launch_capsule_revision IS DISTINCT FROM NEW.launch_capsule_revision
       OR OLD.launch_capsule_json IS DISTINCT FROM NEW.launch_capsule_json
       OR OLD.activation_payload_identity IS DISTINCT FROM NEW.activation_payload_identity
       OR OLD.payload_release_authority IS DISTINCT FROM NEW.payload_release_authority
       OR OLD.start_effect_root_id IS DISTINCT FROM NEW.start_effect_root_id THEN
        IF (OLD.launch_capsule_json::jsonb #>> '{policySettings,workspaceBinding}') = 'provisional'
           AND OLD.desired_progress = 'progressing'
           AND OLD.start_phase = 'planned'
           AND OLD.allocation_fence_nonce IS NULL
           AND OLD.launch_fence_nonce IS NULL
           AND OLD.payload_pin_state IN ('unpinned', 'not_required')
           AND NEW.payload_release_authority IS NOT DISTINCT FROM OLD.payload_release_authority
           AND NEW.start_effect_root_id IS NOT DISTINCT FROM OLD.start_effect_root_id
           -- The replacement is itself no longer provisional, which is what
           -- makes the swap happen once.
           AND (NEW.launch_capsule_json::jsonb #>> '{policySettings,workspaceBinding}')
               IS DISTINCT FROM 'provisional' THEN
            RETURN NEW;
        END IF;
        RAISE EXCEPTION 'session obligation launch capsule is immutable';
    END IF;
    RETURN NEW;
END
$$;
