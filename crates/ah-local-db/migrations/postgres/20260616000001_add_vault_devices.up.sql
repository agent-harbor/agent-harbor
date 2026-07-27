-- E2E-encrypted credential vault: per-device enrollment records (PostgreSQL).
--
-- PostgreSQL equivalent of the SQLite `vault_devices` migration. See
-- specs/Public/Platform-Login-and-Credential-Sync.md (milestone M3) and the
-- SQLite up-migration for the full rationale. The platform is a blind relay:
-- it stores only public keys, opaque ciphertext (the UMK wrapped to the
-- device's X25519 public key) and non-secret metadata; never an unwrapped key.
--
-- Binary blobs are stored hex-encoded as TEXT so the `Any`-driver handlers bind
-- strings identically on SQLite and PostgreSQL. `user_id` is intentionally NOT
-- a foreign key here: the `users` table is provisioned by the platform-side
-- schema (not part of this PostgreSQL migration set), so we avoid a dangling
-- reference and enforce referential integrity at the application layer, exactly
-- as the `device_authorizations` PostgreSQL migration does.

CREATE TABLE IF NOT EXISTS vault_devices (
    id                       TEXT PRIMARY KEY,
    user_id                  TEXT NOT NULL,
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
