-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261004000001_vault_storage_split: the personal vault rows move
-- back into `vault_devices`, `vault_objects` and `vault_team_members` with a
-- NULL `org_id`, and the three `user_vault_*` relations are dropped.
--
-- It runs on a converged hosted database, where `ah-migrate` forces row-level
-- security on all six relations and the migrating owner matches none of their
-- policies, so FORCE is lifted first. The pre-split relations carried no
-- row-level security at all (they were open gaps), and a binary from before
-- the split runs `ah-vault-sync` unsigned, which a forced policy would leave
-- seeing no row. So the revert also returns the three relations to that
-- posture: every policy is dropped and row-level security is disabled. Their
-- grants are the converged, narrower ones until the older binary's platform
-- pass grants the request role its schema-wide privileges again.
--
-- The directory's older key, `(user_id, team_id, member_id)`, cannot hold an
-- entry that one user published for the same team and member in two
-- organizations, or in an organization and in the personal vault. The key is
-- restored before the personal rows return, so in that case the revert fails
-- and the runner's transaction changes nothing; an operator removes the
-- duplicate entries first.

DO $ah_vault_storage_split_down$
DECLARE
    relation_name text;
    existing_policy name;
BEGIN
    FOREACH relation_name IN ARRAY ARRAY[
        'vault_devices', 'vault_objects', 'vault_team_members',
        'user_vault_devices', 'user_vault_objects', 'user_vault_team_members'
    ] LOOP
        EXECUTE pg_catalog.format('ALTER TABLE %I NO FORCE ROW LEVEL SECURITY', relation_name);
    END LOOP;

    ALTER TABLE vault_devices
        DROP CONSTRAINT vault_devices_org_id_user_id_device_id_key,
        ALTER COLUMN org_id DROP NOT NULL;
    CREATE UNIQUE INDEX idx_vault_devices_user_personal_device
        ON vault_devices USING btree (user_id, device_id) WHERE (org_id IS NULL);
    CREATE UNIQUE INDEX idx_vault_devices_user_tenant_device
        ON vault_devices USING btree (user_id, org_id, device_id) WHERE (org_id IS NOT NULL);

    ALTER TABLE vault_objects
        DROP CONSTRAINT vault_objects_org_id_user_id_object_id_key,
        ALTER COLUMN org_id DROP NOT NULL;
    CREATE UNIQUE INDEX idx_vault_objects_user_personal_object
        ON vault_objects USING btree (user_id, object_id) WHERE (org_id IS NULL);
    CREATE UNIQUE INDEX idx_vault_objects_user_tenant_object
        ON vault_objects USING btree (user_id, org_id, object_id) WHERE (org_id IS NOT NULL);

    ALTER TABLE vault_team_members
        DROP CONSTRAINT vault_team_members_org_id_user_id_team_id_member_id_key,
        ALTER COLUMN org_id DROP NOT NULL,
        ADD CONSTRAINT vault_team_members_user_id_team_id_member_id_key
            UNIQUE (user_id, team_id, member_id);

    INSERT INTO vault_devices (
        id, user_id, org_id, device_id, device_name, x25519_public,
        ed25519_public, wrapped_umk, inviter_signature, identity_x25519_public,
        identity_ed25519_public, created_at, updated_at
    )
    SELECT id, user_id, NULL, device_id, device_name, x25519_public,
           ed25519_public, wrapped_umk, inviter_signature, identity_x25519_public,
           identity_ed25519_public, created_at, updated_at
      FROM user_vault_devices;

    INSERT INTO vault_objects (
        id, user_id, org_id, object_id, version, ciphertext, created_at, updated_at
    )
    SELECT id, user_id, NULL, object_id, version, ciphertext, created_at, updated_at
      FROM user_vault_objects;

    INSERT INTO vault_team_members (
        id, user_id, org_id, team_id, member_id, x25519_public, ed25519_public,
        is_refresher, created_at, updated_at
    )
    SELECT id, user_id, NULL, team_id, member_id, x25519_public, ed25519_public,
           is_refresher, created_at, updated_at
      FROM user_vault_team_members;

    DROP TABLE user_vault_devices;
    DROP TABLE user_vault_objects;
    DROP TABLE user_vault_team_members;

    FOREACH relation_name IN ARRAY ARRAY['vault_devices', 'vault_objects', 'vault_team_members'] LOOP
        FOR existing_policy IN
            SELECT existing.polname FROM pg_catalog.pg_policy existing
             WHERE existing.polrelid = relation_name::regclass
        LOOP
            EXECUTE pg_catalog.format('DROP POLICY %I ON %I', existing_policy, relation_name);
        END LOOP;
        EXECUTE pg_catalog.format('ALTER TABLE %I DISABLE ROW LEVEL SECURITY', relation_name);
    END LOOP;
END
$ah_vault_storage_split_down$;
