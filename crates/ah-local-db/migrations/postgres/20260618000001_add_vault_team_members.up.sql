-- E2E-encrypted credential vault: team membership directory (PostgreSQL).
--
-- PostgreSQL equivalent of the SQLite `vault_team_members` migration. See
-- specs/Public/Platform-Login-and-Credential-Sync.md (milestone M15) and the
-- SQLite up-migration for the full rationale. The platform is a blind relay: it
-- stores only members' PUBLISHED public keys (X25519 + Ed25519) plus non-secret
-- membership metadata; it never holds a private key and never decrypts anything.
--
-- Public keys are stored hex-encoded as TEXT so the `Any`-driver handlers bind
-- strings identically on SQLite and PostgreSQL. `user_id` REFERENCES users(id)
-- ON DELETE CASCADE, matching the SQLite migration: the `users` table is part
-- of this PostgreSQL set (see `20260419000001_platform_schema`), so the FK is
-- restored for full semantic equivalence across both backends. The M5
-- TeamMembershipStore upserts the `users` row before publishing a membership
-- precisely so this FK holds on PostgreSQL.

CREATE TABLE IF NOT EXISTS vault_team_members (
    id              TEXT PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_id       TEXT,
    team_id         TEXT NOT NULL,
    member_id       TEXT NOT NULL,
    x25519_public   TEXT NOT NULL,
    ed25519_public  TEXT NOT NULL,
    -- Stored as an INTEGER flag (0/1) rather than BOOLEAN so the sqlx `Any`
    -- driver binds/reads it identically on SQLite and PostgreSQL (mirroring the
    -- `version` / `email_verified` / `allowed` columns elsewhere in the schema).
    is_refresher    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE (user_id, team_id, member_id)
);

CREATE INDEX IF NOT EXISTS idx_vault_team_members_user_id
    ON vault_team_members(user_id);
CREATE INDEX IF NOT EXISTS idx_vault_team_members_team
    ON vault_team_members(tenant_id, team_id);
