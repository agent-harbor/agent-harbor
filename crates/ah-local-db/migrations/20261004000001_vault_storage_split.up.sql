-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The vault-sync storage is split by owner kind. This mirrors the PostgreSQL
-- migration of the same version, which explains why: a NULL `org_id` meant
-- the personal vault, and no row-level security policy can isolate a relation
-- that holds both owner kinds. Personal rows move to three new relations keyed
-- by the user alone (`user_vault_devices`, `user_vault_objects`,
-- `user_vault_team_members`); `vault_devices`, `vault_objects` and
-- `vault_team_members` keep only organization rows, with a NOT NULL `org_id`
-- that leads their unique keys. The directory's key gains `org_id`.
--
-- SQLite cannot make a column NOT NULL or change a table constraint in place,
-- so each organization relation is rebuilt, in the migration runner's
-- transaction, with its original column order and indexes. Rows keep their
-- `id`; nothing is lost.

CREATE TABLE user_vault_devices (
    id                       TEXT PRIMARY KEY,
    user_id                  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_id                TEXT NOT NULL,
    device_name              TEXT NOT NULL,
    x25519_public            TEXT NOT NULL,
    ed25519_public           TEXT NOT NULL,
    wrapped_umk              TEXT NOT NULL,
    inviter_signature        TEXT NOT NULL DEFAULT '',
    identity_x25519_public   TEXT NOT NULL,
    identity_ed25519_public  TEXT NOT NULL,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL,
    UNIQUE (user_id, device_id)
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

CREATE TABLE vault_devices_by_org (
    id                       TEXT PRIMARY KEY,
    user_id                  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id                   TEXT NOT NULL,
    device_id                TEXT NOT NULL,
    device_name              TEXT NOT NULL,
    x25519_public            TEXT NOT NULL,
    ed25519_public           TEXT NOT NULL,
    wrapped_umk              TEXT NOT NULL,
    inviter_signature        TEXT NOT NULL DEFAULT '',
    identity_x25519_public   TEXT NOT NULL,
    identity_ed25519_public  TEXT NOT NULL,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL,
    UNIQUE (org_id, user_id, device_id)
);

INSERT INTO vault_devices_by_org (
    id, user_id, org_id, device_id, device_name, x25519_public, ed25519_public,
    wrapped_umk, inviter_signature, identity_x25519_public,
    identity_ed25519_public, created_at, updated_at
)
SELECT id, user_id, org_id, device_id, device_name, x25519_public, ed25519_public,
       wrapped_umk, inviter_signature, identity_x25519_public,
       identity_ed25519_public, created_at, updated_at
  FROM vault_devices
 WHERE org_id IS NOT NULL;

DROP TABLE vault_devices;

ALTER TABLE vault_devices_by_org RENAME TO vault_devices;

CREATE INDEX idx_vault_devices_tenant_id
    ON vault_devices(org_id);
CREATE INDEX idx_vault_devices_user_id
    ON vault_devices(user_id);

CREATE TABLE user_vault_objects (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    object_id   TEXT NOT NULL,
    version     INTEGER NOT NULL,
    ciphertext  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    UNIQUE (user_id, object_id)
);

INSERT INTO user_vault_objects (
    id, user_id, object_id, version, ciphertext, created_at, updated_at
)
SELECT id, user_id, object_id, version, ciphertext, created_at, updated_at
  FROM vault_objects
 WHERE org_id IS NULL;

CREATE TABLE vault_objects_by_org (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id      TEXT NOT NULL,
    object_id   TEXT NOT NULL,
    version     INTEGER NOT NULL,
    ciphertext  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    UNIQUE (org_id, user_id, object_id)
);

INSERT INTO vault_objects_by_org (
    id, user_id, org_id, object_id, version, ciphertext, created_at, updated_at
)
SELECT id, user_id, org_id, object_id, version, ciphertext, created_at, updated_at
  FROM vault_objects
 WHERE org_id IS NOT NULL;

DROP TABLE vault_objects;

ALTER TABLE vault_objects_by_org RENAME TO vault_objects;

CREATE INDEX idx_vault_objects_tenant_id
    ON vault_objects(org_id);
CREATE INDEX idx_vault_objects_user_id
    ON vault_objects(user_id);

CREATE TABLE user_vault_team_members (
    -- Surrogate primary key (random UUID).
    id              TEXT PRIMARY KEY,
    -- The user who published this entry in their personal directory.
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- The logical team id this membership belongs to.
    team_id         TEXT NOT NULL,
    -- The stable member id (e.g. a platform user id / handle).
    member_id       TEXT NOT NULL,
    -- The member's PUBLISHED X25519 public key (hex). NEVER a private key.
    x25519_public   TEXT NOT NULL,
    -- The member's PUBLISHED Ed25519 public key (hex). NEVER a private key.
    ed25519_public  TEXT NOT NULL,
    -- Whether this member is the team's authorized refresher (advisory).
    is_refresher    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    -- A member appears at most once per (owning user, team).
    UNIQUE (user_id, team_id, member_id)
);

INSERT INTO user_vault_team_members (
    id, user_id, team_id, member_id, x25519_public, ed25519_public,
    is_refresher, created_at, updated_at
)
SELECT id, user_id, team_id, member_id, x25519_public, ed25519_public,
       is_refresher, created_at, updated_at
  FROM vault_team_members
 WHERE org_id IS NULL;

CREATE TABLE vault_team_members_by_org (
    -- Surrogate primary key (random UUID).
    id              TEXT PRIMARY KEY,
    -- The user who published this entry in the organization's directory.
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- The organization whose directory holds the entry.
    org_id          TEXT NOT NULL,
    -- The logical team id this membership belongs to.
    team_id         TEXT NOT NULL,
    -- The stable member id (e.g. a platform user id / handle).
    member_id       TEXT NOT NULL,
    -- The member's PUBLISHED X25519 public key (hex). NEVER a private key.
    x25519_public   TEXT NOT NULL,
    -- The member's PUBLISHED Ed25519 public key (hex). NEVER a private key.
    ed25519_public  TEXT NOT NULL,
    -- Whether this member is the team's authorized refresher (advisory).
    is_refresher    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    -- A member appears at most once per (organization, owning user, team).
    UNIQUE (org_id, user_id, team_id, member_id)
);

INSERT INTO vault_team_members_by_org (
    id, user_id, org_id, team_id, member_id, x25519_public, ed25519_public,
    is_refresher, created_at, updated_at
)
SELECT id, user_id, org_id, team_id, member_id, x25519_public, ed25519_public,
       is_refresher, created_at, updated_at
  FROM vault_team_members
 WHERE org_id IS NOT NULL;

DROP TABLE vault_team_members;

ALTER TABLE vault_team_members_by_org RENAME TO vault_team_members;

CREATE INDEX idx_vault_team_members_team
    ON vault_team_members(org_id, team_id);
CREATE INDEX idx_vault_team_members_user_id
    ON vault_team_members(user_id);
