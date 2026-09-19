-- E2E-encrypted credential vault: team membership directory (milestone M15).
--
-- Backs the platform-side blind-relay team membership directory endpoints under
-- `/api/v1/vault/teams/{team}/members` specified in
-- specs/Public/Platform-Login-and-Credential-Sync.md ("Authorized refresher,
-- shared use" and "Device Enrollment and Trust"), milestone M15. The platform
-- is a blind relay and metadata authority: it stores ONLY members' PUBLISHED
-- public keys (X25519 + Ed25519) plus non-secret membership metadata, scoped to
-- the owning user/tenant. It NEVER stores a private key and never decrypts
-- anything.
--
-- The directory lets `ah credentials share --refresher <member>` resolve a
-- non-self refresher's published Ed25519 key so that member can be designated
-- the team's authorized refresher (the cryptographic guarantee remains the M7
-- client-verified signature against this published key).
--
-- The `is_refresher` flag marks the team's authorized refresher. It powers the
-- platform's ADVISORY write-ACL on the object store (defense-in-depth): a
-- shared-object PUT whose declared signer is not the team's authorized refresher
-- is rejected with 403. This is advisory only — clients still cryptographically
-- verify the M7 provenance signature; the platform check never replaces it.
--
-- Public keys are stored hex-encoded as TEXT so the platform handlers — which
-- run over the sqlx `Any` driver and bind strings identically on SQLite and
-- PostgreSQL — behave the same on both backends, matching the convention
-- established by `vault_devices` and `vault_objects`.

CREATE TABLE IF NOT EXISTS vault_team_members (
    -- Surrogate primary key (random UUID).
    id              TEXT PRIMARY KEY,
    -- Owning user (the authenticated bearer subject) who published this entry.
    -- Scopes every read/write so a caller only ever sees their own tenant's
    -- directory rows.
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Tenant/org the directory entry is scoped to (NULL for a personal vault),
    -- taken from the bearer token's tenant claim. Enforces tenant isolation.
    tenant_id       TEXT,
    -- The logical team id this membership belongs to.
    team_id         TEXT NOT NULL,
    -- The stable member id (e.g. a platform user id / handle).
    member_id       TEXT NOT NULL,
    -- The member's PUBLISHED X25519 public key (hex). Used to wrap the Team Key
    -- to this member. NEVER a private key.
    x25519_public   TEXT NOT NULL,
    -- The member's PUBLISHED Ed25519 public key (hex). Used to verify the
    -- member's signed shared-secret versions and to designate them as the
    -- authorized refresher. NEVER a private key.
    ed25519_public  TEXT NOT NULL,
    -- Whether this member is the team's authorized refresher (the only member
    -- whose shared-object writes the advisory ACL accepts). At most one member
    -- per (tenant, team) is expected to carry this; it is non-authoritative
    -- metadata — the binding cryptographic guarantee is the M7 signature.
    is_refresher    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    -- A given member id appears at most once per (owning user, team);
    -- re-publishing updates the existing row. Keyed on the non-null `user_id`
    -- (rather than the nullable `tenant_id`) so the constraint behaves
    -- identically on SQLite and PostgreSQL — NULL tenant_ids would otherwise be
    -- treated as distinct in a UNIQUE constraint.
    UNIQUE (user_id, team_id, member_id)
);

CREATE INDEX IF NOT EXISTS idx_vault_team_members_user_id
    ON vault_team_members(user_id);
CREATE INDEX IF NOT EXISTS idx_vault_team_members_team
    ON vault_team_members(tenant_id, team_id);
