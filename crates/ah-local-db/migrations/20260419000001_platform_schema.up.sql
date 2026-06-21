-- M0: Platform foundation tables owned by the durable-HA / local store.
--
-- RECONCILIATION (M0d): the AUTHORITATIVE platform schema — the RLS-bearing,
-- four-role, forced-tenant-isolation definition of the commercial tables
-- (org_members, invitations, subscriptions, payment_methods, invoices,
-- managed_executors, the billing-durability set, …) — now lives in ONE place:
--   platform/crates/ah-platform-api/src/schema/{sqlite,postgres,rls}.sql
-- driven by `ah_platform_api::schema::run_migrations`. That schema enables +
-- FORCES Row-Level Security and is applied on hosted-cell boot by
-- `ah_platform_api::hosted_cell::boot_hosted_cell`, which also runs the boot
-- assertion (`security::ensure_hosted_db_safe`).
--
-- Previously this migration ALSO defined those commercial tables, but WITHOUT
-- RLS (a second, RLS-free definition of the same tenant tables). That
-- duplicate has been RETIRED so production can never end up with the non-RLS
-- shape winning via `CREATE TABLE IF NOT EXISTS`. This migration now creates
-- ONLY what the durable-HA / local layer itself owns:
--
--   * the `tenants` billing/plan columns (read by the local store + UI); and
--   * the `users` identity table — required here because the M5 credential-vault
--     directory (`vault_team_members`, added by a later migration) carries a
--     `user_id` FK to `users(id)`, and the TeamMembershipStore upserts a `users`
--     row before publishing a membership so the FK holds on both backends.
--
-- The commercial tables are NOT created here anymore; the platform-api schema is
-- the single source of truth for them.

-- Enable foreign key enforcement
PRAGMA foreign_keys = ON;

-- =============================================================================
-- Extend tenants table with billing/plan columns
-- =============================================================================

ALTER TABLE tenants ADD COLUMN stripe_customer_id TEXT;
ALTER TABLE tenants ADD COLUMN plan TEXT NOT NULL DEFAULT 'free';
ALTER TABLE tenants ADD COLUMN plan_seats_limit INTEGER;
ALTER TABLE tenants ADD COLUMN billing_email TEXT;
ALTER TABLE tenants ADD COLUMN trial_ends_at TEXT;

CREATE INDEX IF NOT EXISTS idx_tenants_stripe_customer_id ON tenants(stripe_customer_id);

-- =============================================================================
-- Users (identity table) — owned here for the credential-vault FK (see header).
-- The AUTHORITATIVE platform schema also defines `users` (a superset with the
-- credential tables in their own rows); both use `CREATE TABLE IF NOT EXISTS`
-- with a compatible base column set so whichever runs first wins and the other
-- is a no-op. Credential columns (oauth/passkey/totp) are NOT defined here —
-- they belong to the platform-api schema's dedicated tables.
-- =============================================================================

CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,                    -- UUID
    email TEXT NOT NULL UNIQUE,
    email_verified INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    password_hash TEXT,
    name TEXT,
    avatar_url TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
