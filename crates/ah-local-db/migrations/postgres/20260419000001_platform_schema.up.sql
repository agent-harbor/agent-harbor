-- M0: Platform foundation tables owned by the durable-HA store (PostgreSQL).
--
-- RECONCILIATION (M0d): the AUTHORITATIVE platform schema — the RLS-bearing,
-- four-role, forced-tenant-isolation definition of the commercial tables — now
-- lives in ONE place: platform/crates/ah-platform-api/src/schema/, driven by
-- `ah_platform_api::schema::run_migrations` and applied on hosted-cell boot by
-- `ah_platform_api::hosted_cell::boot_hosted_cell` (which also runs the boot
-- assertion `security::ensure_hosted_db_safe`). This migration previously ALSO
-- defined those commercial tables WITHOUT RLS; that duplicate has been RETIRED.
--
-- This migration now creates ONLY what the durable-HA layer itself owns:
--   * the `tenants` billing/plan columns; and
--   * the `users` identity table — required by the M5 credential-vault
--     directory (`vault_team_members`) FK `user_id -> users(id)`. The
--     TeamMembershipStore upserts the `users` row before publishing a
--     membership so the FK holds on PostgreSQL too.
--
-- Type mapping vs the SQLite source — chosen so the sqlx `Any`-driver stores
-- bind values IDENTICALLY on SQLite and PostgreSQL:
--   * Timestamps are TEXT (ISO-8601), because the stores bind `db_now()` as a
--     string. A TIMESTAMPTZ column would reject a bound TEXT value.
--   * Booleans are INTEGER (0/1), mirroring the SQLite schema.
--   * `users.id` stays TEXT (UUID string) to match the SQLite schema and the
--     TEXT user ids the durable-HA stores bind.

-- =============================================================================
-- Extend tenants table with billing/plan columns
-- =============================================================================

ALTER TABLE tenants ADD COLUMN IF NOT EXISTS stripe_customer_id TEXT;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS plan TEXT NOT NULL DEFAULT 'free';
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS plan_seats_limit INTEGER;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS billing_email TEXT;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS trial_ends_at TEXT;

CREATE INDEX IF NOT EXISTS idx_tenants_stripe_customer_id ON tenants(stripe_customer_id);

-- =============================================================================
-- Users (identity table) — owned here for the credential-vault FK (see header).
-- Base column set is compatible with the authoritative platform-api `users`
-- definition; both use CREATE TABLE IF NOT EXISTS. Credential columns
-- (oauth/passkey/totp) are NOT defined here — they belong to the platform-api
-- schema's dedicated tables.
-- =============================================================================

CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,                    -- UUID
    email TEXT NOT NULL UNIQUE,
    email_verified INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    password_hash TEXT,
    name TEXT,
    avatar_url TEXT,
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    updated_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
