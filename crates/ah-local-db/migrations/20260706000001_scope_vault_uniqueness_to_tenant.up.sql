-- Scope vault device/object uniqueness to the same authority boundary used by
-- the HTTP handlers: (user_id, tenant_id) for org vaults, and (user_id) for the
-- personal NULL-tenant vault. SQLite cannot drop table UNIQUE constraints in
-- place, so recreate the two tables without the old per-user-only constraints.

DROP INDEX IF EXISTS idx_vault_devices_user_id;
DROP INDEX IF EXISTS idx_vault_devices_tenant_id;

CREATE TABLE vault_devices_new (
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
    updated_at               TEXT NOT NULL
);

INSERT INTO vault_devices_new (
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
ALTER TABLE vault_devices_new RENAME TO vault_devices;

CREATE INDEX IF NOT EXISTS idx_vault_devices_user_id
    ON vault_devices(user_id);
CREATE INDEX IF NOT EXISTS idx_vault_devices_tenant_id
    ON vault_devices(tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_devices_user_tenant_device
    ON vault_devices(user_id, tenant_id, device_id)
    WHERE tenant_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_devices_user_personal_device
    ON vault_devices(user_id, device_id)
    WHERE tenant_id IS NULL;

DROP INDEX IF EXISTS idx_vault_objects_user_id;
DROP INDEX IF EXISTS idx_vault_objects_tenant_id;

CREATE TABLE vault_objects_new (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_id   TEXT,
    object_id   TEXT NOT NULL,
    version     INTEGER NOT NULL,
    ciphertext  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

INSERT INTO vault_objects_new (
    id, user_id, tenant_id, object_id, version, ciphertext, created_at, updated_at
)
SELECT
    id, user_id, tenant_id, object_id, version, ciphertext, created_at, updated_at
FROM vault_objects;

DROP TABLE vault_objects;
ALTER TABLE vault_objects_new RENAME TO vault_objects;

CREATE INDEX IF NOT EXISTS idx_vault_objects_user_id
    ON vault_objects(user_id);
CREATE INDEX IF NOT EXISTS idx_vault_objects_tenant_id
    ON vault_objects(tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_objects_user_tenant_object
    ON vault_objects(user_id, tenant_id, object_id)
    WHERE tenant_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_vault_objects_user_personal_object
    ON vault_objects(user_id, object_id)
    WHERE tenant_id IS NULL;
