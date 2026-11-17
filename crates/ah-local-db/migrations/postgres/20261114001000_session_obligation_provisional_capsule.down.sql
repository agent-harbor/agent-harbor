-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261114001000_session_obligation_provisional_capsule.

CREATE OR REPLACE FUNCTION reject_session_obligation_capsule_mutation() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF OLD.launch_capsule_revision IS DISTINCT FROM NEW.launch_capsule_revision
       OR OLD.launch_capsule_json IS DISTINCT FROM NEW.launch_capsule_json
       OR OLD.activation_payload_identity IS DISTINCT FROM NEW.activation_payload_identity
       OR OLD.payload_release_authority IS DISTINCT FROM NEW.payload_release_authority
       OR OLD.start_effect_root_id IS DISTINCT FROM NEW.start_effect_root_id THEN
        RAISE EXCEPTION 'session obligation launch capsule is immutable';
    END IF;
    RETURN NEW;
END
$$;
