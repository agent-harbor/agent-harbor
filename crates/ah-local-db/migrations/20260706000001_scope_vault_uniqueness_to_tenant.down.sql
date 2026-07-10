DROP INDEX IF EXISTS idx_vault_devices_user_tenant_device;
DROP INDEX IF EXISTS idx_vault_devices_user_personal_device;
DROP INDEX IF EXISTS idx_vault_devices_user_id;
DROP INDEX IF EXISTS idx_vault_devices_tenant_id;

CREATE TABLE vault_devices_old (
    id                       TEXT PRIMARY KEY,
    user_id                  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_id                TEXT,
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

INSERT INTO vault_devices_old (
    id, user_id, tenant_id, device_id, device_name, x25519_public,
    ed25519_public, wrapped_umk, inviter_signature, identity_x25519_public,
    identity_ed25519_public, created_at, updated_at
)
SELECT
    id, user_id, tenant_id, device_id, device_name, x25519_public,
    ed25519_public, wrapped_umk, inviter_signature, identity_x25519_public,
    identity_ed25519_public, created_at, updated_at
FROM vault_devices;

DROP TABLE vault_devices;
ALTER TABLE vault_devices_old RENAME TO vault_devices;

CREATE INDEX IF NOT EXISTS idx_vault_devices_user_id
    ON vault_devices(user_id);
CREATE INDEX IF NOT EXISTS idx_vault_devices_tenant_id
    ON vault_devices(tenant_id);

DROP INDEX IF EXISTS idx_vault_objects_user_tenant_object;
DROP INDEX IF EXISTS idx_vault_objects_user_personal_object;
DROP INDEX IF EXISTS idx_vault_objects_user_id;
DROP INDEX IF EXISTS idx_vault_objects_tenant_id;

CREATE TABLE vault_objects_old (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_id   TEXT,
    object_id   TEXT NOT NULL,
    version     INTEGER NOT NULL,
    ciphertext  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    UNIQUE (user_id, object_id)
);

INSERT INTO vault_objects_old (
    id, user_id, tenant_id, object_id, version, ciphertext, created_at, updated_at
)
SELECT
    id, user_id, tenant_id, object_id, version, ciphertext, created_at, updated_at
FROM vault_objects;

DROP TABLE vault_objects;
ALTER TABLE vault_objects_old RENAME TO vault_objects;

CREATE INDEX IF NOT EXISTS idx_vault_objects_user_id
    ON vault_objects(user_id);
CREATE INDEX IF NOT EXISTS idx_vault_objects_tenant_id
    ON vault_objects(tenant_id);
