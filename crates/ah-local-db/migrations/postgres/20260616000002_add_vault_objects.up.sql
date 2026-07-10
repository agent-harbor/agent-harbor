-- E2E-encrypted credential vault: opaque encrypted object store (PostgreSQL).
--
-- PostgreSQL equivalent of the SQLite `vault_objects` migration. See
-- specs/Public/Platform-Login-and-Credential-Sync.md (milestone M4) and the
-- SQLite up-migration for the full rationale. The platform is a blind relay: it
-- stores only opaque ciphertext plus non-secret metadata (object id, version,
-- timestamps); it never holds a key and never decrypts an object.
--
-- Ciphertext is stored hex-encoded as TEXT so the `Any`-driver handlers bind
-- strings identically on SQLite and PostgreSQL. `user_id` is intentionally NOT
-- a foreign key here: the `users` table is provisioned by the platform-side
-- schema (not part of this PostgreSQL migration set), so we avoid a dangling
-- reference and enforce referential integrity at the application layer, exactly
-- as the `vault_devices` / `device_authorizations` PostgreSQL migrations do.

CREATE TABLE IF NOT EXISTS vault_objects (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL,
    tenant_id   TEXT,
    object_id   TEXT NOT NULL,
    version     BIGINT NOT NULL,
    ciphertext  TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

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
