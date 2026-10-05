-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261004000001_vault_storage_split: `vault_devices`,
-- `vault_objects` and `vault_team_members` are rebuilt with a nullable
-- `org_id` and their original keys, the personal rows return with a NULL
-- `org_id`, and the three `user_vault_*` relations are dropped. The
-- directory's older key, `(user_id, team_id, member_id)`, cannot hold an
-- entry one user published for the same team and member twice (in two
-- organizations, or in an organization and the personal vault); the copy then
-- fails and the runner's transaction changes nothing.

CREATE TABLE vault_devices_with_personal (
    id                       TEXT PRIMARY KEY,
    user_id                  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id                   TEXT,
    device_id                TEXT NOT NULL,
    device_name              TEXT NOT NULL,
    x25519_public            TEXT NOT NULL,
    ed25519_public           TEXT NOT NULL,
    wrapped_umk              TEXT NOT NULL,
    inviter_signature        TEXT NOT NULL DEFAULT '',
    identity_x25519_public   TEXT NOT NULL,
    identity_ed25519_public  TEXT NOT NULL,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL
);

INSERT INTO vault_devices_with_personal (
    id, user_id, org_id, device_id, device_name, x25519_public, ed25519_public,
    wrapped_umk, inviter_signature, identity_x25519_public,
    identity_ed25519_public, created_at, updated_at
)
SELECT id, user_id, org_id, device_id, device_name, x25519_public, ed25519_public,
       wrapped_umk, inviter_signature, identity_x25519_public,
       identity_ed25519_public, created_at, updated_at
  FROM vault_devices
UNION ALL
SELECT id, user_id, NULL, device_id, device_name, x25519_public, ed25519_public,
       wrapped_umk, inviter_signature, identity_x25519_public,
       identity_ed25519_public, created_at, updated_at
  FROM user_vault_devices;

DROP TABLE vault_devices;
DROP TABLE user_vault_devices;

ALTER TABLE vault_devices_with_personal RENAME TO vault_devices;

CREATE INDEX idx_vault_devices_tenant_id
    ON vault_devices(org_id);
CREATE INDEX idx_vault_devices_user_id
    ON vault_devices(user_id);
CREATE UNIQUE INDEX idx_vault_devices_user_personal_device
    ON vault_devices(user_id, device_id)
    WHERE org_id IS NULL;
CREATE UNIQUE INDEX idx_vault_devices_user_tenant_device
    ON vault_devices(user_id, org_id, device_id)
    WHERE org_id IS NOT NULL;

CREATE TABLE vault_objects_with_personal (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id      TEXT,
    object_id   TEXT NOT NULL,
    version     INTEGER NOT NULL,
    ciphertext  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

INSERT INTO vault_objects_with_personal (
    id, user_id, org_id, object_id, version, ciphertext, created_at, updated_at
)
SELECT id, user_id, org_id, object_id, version, ciphertext, created_at, updated_at
  FROM vault_objects
UNION ALL
SELECT id, user_id, NULL, object_id, version, ciphertext, created_at, updated_at
  FROM user_vault_objects;

DROP TABLE vault_objects;
DROP TABLE user_vault_objects;

ALTER TABLE vault_objects_with_personal RENAME TO vault_objects;

CREATE INDEX idx_vault_objects_tenant_id
    ON vault_objects(org_id);
CREATE INDEX idx_vault_objects_user_id
    ON vault_objects(user_id);
CREATE UNIQUE INDEX idx_vault_objects_user_personal_object
    ON vault_objects(user_id, object_id)
    WHERE org_id IS NULL;
CREATE UNIQUE INDEX idx_vault_objects_user_tenant_object
    ON vault_objects(user_id, org_id, object_id)
    WHERE org_id IS NOT NULL;

CREATE TABLE vault_team_members_with_personal (
    id              TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id          TEXT,
    team_id         TEXT NOT NULL,
    member_id       TEXT NOT NULL,
    x25519_public   TEXT NOT NULL,
    ed25519_public  TEXT NOT NULL,
    is_refresher    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE (user_id, team_id, member_id)
);

INSERT INTO vault_team_members_with_personal (
    id, user_id, org_id, team_id, member_id, x25519_public, ed25519_public,
    is_refresher, created_at, updated_at
)
SELECT id, user_id, org_id, team_id, member_id, x25519_public, ed25519_public,
       is_refresher, created_at, updated_at
  FROM vault_team_members
UNION ALL
SELECT id, user_id, NULL, team_id, member_id, x25519_public, ed25519_public,
       is_refresher, created_at, updated_at
  FROM user_vault_team_members;

DROP TABLE vault_team_members;
DROP TABLE user_vault_team_members;

ALTER TABLE vault_team_members_with_personal RENAME TO vault_team_members;

CREATE INDEX idx_vault_team_members_team
    ON vault_team_members(org_id, team_id);
CREATE INDEX idx_vault_team_members_user_id
    ON vault_team_members(user_id);
