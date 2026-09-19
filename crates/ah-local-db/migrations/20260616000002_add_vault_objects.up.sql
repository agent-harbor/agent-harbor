-- E2E-encrypted credential vault: opaque encrypted object store.
--
-- Backs the platform-side blind-relay object endpoints under
-- `/api/v1/vault/objects` specified in
-- specs/Public/Platform-Login-and-Credential-Sync.md ("Sync Protocol"),
-- milestone M4. The platform is a blind relay and metadata authority: it stores
-- ONLY opaque ciphertext plus non-secret metadata (object id, version,
-- timestamps), scoped to the owning user/tenant. It NEVER stores a key, never
-- decrypts an object, and never inspects the ciphertext.
--
-- Each object carries a monotonically increasing `version` used for optimistic
-- concurrency control: a write must present the next expected version (a fresh
-- object starts at 1; a replacement must be exactly stored_version + 1),
-- otherwise the platform rejects it with HTTP 409 Conflict. This is the
-- server-side ordering the design's "Ordering & conflict resolution" requires.
--
-- The ciphertext is stored hex-encoded as TEXT so the platform handlers — which
-- run over the sqlx `Any` driver and bind strings identically on SQLite and
-- PostgreSQL — behave the same on both backends, matching the convention
-- established by `vault_devices` and `device_authorizations`.

CREATE TABLE IF NOT EXISTS vault_objects (
    -- Surrogate primary key (random UUID) so the same client-chosen object_id
    -- can never collide across users/tenants.
    id          TEXT PRIMARY KEY,
    -- Owning user (the authenticated bearer subject). Scopes every read/write.
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Tenant/org the object is scoped to (NULL for a personal vault), taken from
    -- the bearer token's tenant claim. Enforces tenant isolation on reads.
    tenant_id   TEXT,
    -- Client-chosen stable object id (e.g. a content/credential identifier).
    -- Unique per user within the tenant/personal vault scope so a PUT replaces
    -- the caller's own prior version without colliding across tenants.
    object_id   TEXT NOT NULL,
    -- Monotonically increasing version for optimistic concurrency. A fresh
    -- object is version 1; each accepted replacement increments by exactly one.
    version     INTEGER NOT NULL,
    -- The sealed credential object, hex-encoded. Opaque ciphertext: the platform
    -- cannot and must not decrypt it. NEVER plaintext, NEVER a key.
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
