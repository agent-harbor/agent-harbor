-- E2E-encrypted credential vault: per-device enrollment records.
--
-- Backs the platform-side blind-relay device-enrollment endpoint
-- (`POST /api/v1/vault/devices`) specified in
-- specs/Public/Platform-Login-and-Credential-Sync.md ("Sync Protocol" and
-- "Device Enrollment and Trust"), milestone M3. The platform is a blind relay
-- and metadata authority: it stores ONLY public keys, opaque ciphertext
-- (the UMK wrapped to the device's X25519 public key) and non-secret metadata.
-- It NEVER stores an unwrapped key and can never decrypt any secret.
--
-- The columns mirror the client-side `EnrollmentUpload` / `DeviceRecord` shape
-- in `crates/ah-vault/src/device.rs`:
--   * the device X25519 / Ed25519 PUBLIC keys (hex);
--   * `wrapped_umk`: the UMK sealed to the device's X25519 public key — opaque
--     ciphertext that only the device's private key can unwrap;
--   * `inviter_signature`: the inviter's Ed25519 signature over the device
--     public keys (empty for a self-enrolled first device);
--   * the published user identity X25519 / Ed25519 public keys.
--
-- Hex (TEXT) storage is used for the binary blobs so the platform handlers —
-- which run over the sqlx `Any` driver and bind strings identically on SQLite
-- and PostgreSQL — behave the same on both backends, matching the convention
-- established by `device_authorizations`.

CREATE TABLE IF NOT EXISTS vault_devices (
    -- Surrogate primary key (random UUID) so the same client-chosen device_id
    -- can never collide across users/tenants.
    id                       TEXT PRIMARY KEY,
    -- Owning user (the authenticated bearer subject). Scopes every read/write.
    user_id                  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Tenant/org the enrollment is scoped to (NULL for a personal vault), taken
    -- from the bearer token's tenant claim. Enforces tenant isolation on reads.
    tenant_id                TEXT,
    -- Client-chosen stable device id (a 128-bit hex token). Unique per user
    -- within the tenant/personal vault scope.
    device_id                TEXT NOT NULL,
    -- Human-readable device name (renameable; non-authoritative).
    device_name              TEXT NOT NULL,
    -- The device's X25519 public key (hex). The UMK is wrapped to this.
    x25519_public            TEXT NOT NULL,
    -- The device's Ed25519 public key (hex). Signs its own enrollment request.
    ed25519_public           TEXT NOT NULL,
    -- The UMK wrapped (sealed-box) to the device X25519 public key, hex-encoded.
    -- Opaque ciphertext: only the device private key can unwrap it. NEVER a key.
    wrapped_umk              TEXT NOT NULL,
    -- The inviter's Ed25519 signature over the device public keys, hex-encoded
    -- (empty string for a self-enrolled first device).
    inviter_signature        TEXT NOT NULL DEFAULT '',
    -- Published user identity public keys (hex), carried with the first device.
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
