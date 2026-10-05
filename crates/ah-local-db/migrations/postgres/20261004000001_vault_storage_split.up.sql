-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The vault-sync storage is split by owner kind
-- (Platform-Login-and-Credential-Sync.md, "Hosted vault storage";
-- Hosted-Tenant-Isolation.md, Batch 9).
--
-- `vault_devices`, `vault_objects` and `vault_team_members` held both of the
-- spec's owner kinds in one relation each: a NULL `org_id` meant the user's
-- personal vault, a non-NULL one an organization's vault. No row-level
-- security policy can isolate that shape. An organization policy hides every
-- personal row from its owner, and a user policy cannot keep two
-- organizations apart. So the personal rows move to three new relations keyed
-- by the user alone, and the original relations keep only organization rows:
--
--   personal (user_id)          organization (org_id NOT NULL)
--   user_vault_devices          vault_devices
--   user_vault_objects          vault_objects
--   user_vault_team_members     vault_team_members
--
-- No relation has a NULL owner any more. `ah-migrate` converges the hosted
-- posture of all six: the personal relations take a forced user policy
-- (`user_id = current_user_id()`), the organization relations the forced
-- tenant floor on `org_id`.
--
-- The new relations have the columns, defaults, keys and foreign keys of the
-- relation each one splits from, minus `org_id`. Their uniqueness is what the
-- personal partial indexes enforced (`(user_id, device_id)`,
-- `(user_id, object_id)`), and for the directory `(user_id, team_id,
-- member_id)`: the key `vault_team_members` had for both kinds, which omitted
-- the organization. The organization relations replace their two partial
-- unique indexes with one key that leads with `org_id`, and the directory's
-- key gains `org_id`, so one user can publish the same member in two
-- organizations.
--
-- Rows keep their `id`, so a moved row is the same row. The move is a copy and
-- a delete inside the runner's single transaction; nothing is lost and no
-- other session sees a partial state.
--
-- The organization relations are not under row-level security before this
-- migration. If one is forced anyway (a database that was converged, reverted
-- and is now upgraded again), the migrating owner matches none of its
-- policies, so FORCE is lifted for the move and restored where it was set.

DO $ah_vault_storage_split$
DECLARE
    devices_forced boolean;
    objects_forced boolean;
    members_forced boolean;
BEGIN
    SELECT relforcerowsecurity INTO devices_forced
      FROM pg_catalog.pg_class WHERE oid = 'vault_devices'::regclass;
    SELECT relforcerowsecurity INTO objects_forced
      FROM pg_catalog.pg_class WHERE oid = 'vault_objects'::regclass;
    SELECT relforcerowsecurity INTO members_forced
      FROM pg_catalog.pg_class WHERE oid = 'vault_team_members'::regclass;
    ALTER TABLE vault_devices NO FORCE ROW LEVEL SECURITY;
    ALTER TABLE vault_objects NO FORCE ROW LEVEL SECURITY;
    ALTER TABLE vault_team_members NO FORCE ROW LEVEL SECURITY;

    CREATE TABLE user_vault_devices (
        id text NOT NULL,
        user_id text NOT NULL,
        device_id text NOT NULL,
        device_name text NOT NULL,
        x25519_public text NOT NULL,
        ed25519_public text NOT NULL,
        wrapped_umk text NOT NULL,
        inviter_signature text DEFAULT ''::text NOT NULL,
        identity_x25519_public text NOT NULL,
        identity_ed25519_public text NOT NULL,
        created_at text NOT NULL,
        updated_at text NOT NULL,
        CONSTRAINT user_vault_devices_pkey PRIMARY KEY (id),
        CONSTRAINT user_vault_devices_user_id_device_id_key UNIQUE (user_id, device_id)
    );

    CREATE TABLE user_vault_objects (
        id text NOT NULL,
        user_id text NOT NULL,
        object_id text NOT NULL,
        version bigint NOT NULL,
        ciphertext text NOT NULL,
        created_at text NOT NULL,
        updated_at text NOT NULL,
        CONSTRAINT user_vault_objects_pkey PRIMARY KEY (id),
        CONSTRAINT user_vault_objects_user_id_object_id_key UNIQUE (user_id, object_id)
    );

    CREATE TABLE user_vault_team_members (
        id text NOT NULL,
        user_id text NOT NULL,
        team_id text NOT NULL,
        member_id text NOT NULL,
        x25519_public text NOT NULL,
        ed25519_public text NOT NULL,
        is_refresher integer DEFAULT 0 NOT NULL,
        created_at text NOT NULL,
        updated_at text NOT NULL,
        CONSTRAINT user_vault_team_members_pkey PRIMARY KEY (id),
        CONSTRAINT user_vault_team_members_user_id_team_id_member_id_key
            UNIQUE (user_id, team_id, member_id),
        CONSTRAINT user_vault_team_members_user_id_fkey
            FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
    );

    INSERT INTO user_vault_devices (
        id, user_id, device_id, device_name, x25519_public, ed25519_public,
        wrapped_umk, inviter_signature, identity_x25519_public,
        identity_ed25519_public, created_at, updated_at
    )
    SELECT id, user_id, device_id, device_name, x25519_public, ed25519_public,
           wrapped_umk, inviter_signature, identity_x25519_public,
           identity_ed25519_public, created_at, updated_at
      FROM vault_devices
     WHERE org_id IS NULL;
    DELETE FROM vault_devices WHERE org_id IS NULL;

    INSERT INTO user_vault_objects (
        id, user_id, object_id, version, ciphertext, created_at, updated_at
    )
    SELECT id, user_id, object_id, version, ciphertext, created_at, updated_at
      FROM vault_objects
     WHERE org_id IS NULL;
    DELETE FROM vault_objects WHERE org_id IS NULL;

    INSERT INTO user_vault_team_members (
        id, user_id, team_id, member_id, x25519_public, ed25519_public,
        is_refresher, created_at, updated_at
    )
    SELECT id, user_id, team_id, member_id, x25519_public, ed25519_public,
           is_refresher, created_at, updated_at
      FROM vault_team_members
     WHERE org_id IS NULL;
    DELETE FROM vault_team_members WHERE org_id IS NULL;

    DROP INDEX idx_vault_devices_user_personal_device;
    DROP INDEX idx_vault_devices_user_tenant_device;
    ALTER TABLE vault_devices
        ALTER COLUMN org_id SET NOT NULL,
        ADD CONSTRAINT vault_devices_org_id_user_id_device_id_key
            UNIQUE (org_id, user_id, device_id);

    DROP INDEX idx_vault_objects_user_personal_object;
    DROP INDEX idx_vault_objects_user_tenant_object;
    ALTER TABLE vault_objects
        ALTER COLUMN org_id SET NOT NULL,
        ADD CONSTRAINT vault_objects_org_id_user_id_object_id_key
            UNIQUE (org_id, user_id, object_id);

    ALTER TABLE vault_team_members
        ALTER COLUMN org_id SET NOT NULL,
        DROP CONSTRAINT vault_team_members_user_id_team_id_member_id_key,
        ADD CONSTRAINT vault_team_members_org_id_user_id_team_id_member_id_key
            UNIQUE (org_id, user_id, team_id, member_id);

    IF devices_forced THEN
        ALTER TABLE vault_devices FORCE ROW LEVEL SECURITY;
    END IF;
    IF objects_forced THEN
        ALTER TABLE vault_objects FORCE ROW LEVEL SECURITY;
    END IF;
    IF members_forced THEN
        ALTER TABLE vault_team_members FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_vault_storage_split$;
