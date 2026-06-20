-- M0: Platform schema for commercial features (PostgreSQL).
--
-- PostgreSQL equivalent of the SQLite `platform_schema` migration. Adds the
-- auth/billing/team/managed-executor tables. The durable-HA layer depends on
-- this migration for the `users` table: the M5 `vault_team_members` directory
-- carries a `user_id` FK to `users(id)`, and the TeamMembershipStore upserts a
-- `users` row before publishing a membership so the FK holds on PostgreSQL too.
--
-- Type mapping vs the SQLite source — chosen so the sqlx `Any`-driver stores
-- bind values IDENTICALLY on SQLite and PostgreSQL (the same discipline the
-- durable-HA / vault PostgreSQL migrations follow):
--   * Timestamps are TEXT (ISO-8601), because the stores bind `db_now()` as a
--     string (`created_at`/`updated_at` on `users` are written by the
--     TeamMembershipStore). A TIMESTAMPTZ column would reject a bound TEXT
--     value with `column ... is of type timestamp with time zone but
--     expression is of type text`.
--   * Booleans are INTEGER (0/1), mirroring the SQLite schema and the
--     `is_refresher` / `email_verified` columns elsewhere in the PG set.
--   * tenants(id) is native UUID in the PG set (see add_multi_tenant_support),
--     so every `org_id` that REFERENCES tenants(id) is UUID here.
--   * `users.id` stays TEXT (UUID string) to match the SQLite schema and the
--     TEXT user ids the durable-HA stores bind.
--   * The SQLite `INTEGER PRIMARY KEY AUTOINCREMENT` becomes BIGINT GENERATED
--     ... AS IDENTITY (PostgreSQL rejects AUTOINCREMENT).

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
-- Users (platform authentication)
-- =============================================================================

CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,                    -- UUID
    email TEXT NOT NULL UNIQUE,
    email_verified INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    password_hash TEXT,
    name TEXT,
    avatar_url TEXT,
    oauth_provider TEXT,                    -- e.g. 'github', 'google'
    oauth_provider_id TEXT,
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    updated_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
CREATE INDEX IF NOT EXISTS idx_users_oauth ON users(oauth_provider, oauth_provider_id);

-- =============================================================================
-- Organization members (team management)
-- =============================================================================

CREATE TABLE IF NOT EXISTS org_members (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'member',    -- 'owner', 'admin', 'member'
    invited_by TEXT REFERENCES users(id),
    joined_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    UNIQUE(org_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_org_members_org_id ON org_members(org_id);
CREATE INDEX IF NOT EXISTS idx_org_members_user_id ON org_members(user_id);

-- =============================================================================
-- Invitations
-- =============================================================================

CREATE TABLE IF NOT EXISTS invitations (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'member',
    token TEXT NOT NULL UNIQUE,
    invited_by TEXT REFERENCES users(id),
    expires_at TEXT NOT NULL,
    accepted_at TEXT,
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_invitations_org_id ON invitations(org_id);
CREATE INDEX IF NOT EXISTS idx_invitations_email ON invitations(email);
CREATE INDEX IF NOT EXISTS idx_invitations_token ON invitations(token);

-- =============================================================================
-- Subscriptions (Stripe)
-- =============================================================================

CREATE TABLE IF NOT EXISTS subscriptions (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_subscription_id TEXT UNIQUE,
    stripe_price_id TEXT,
    plan TEXT NOT NULL,
    status TEXT NOT NULL,                   -- 'active', 'past_due', 'canceled', 'trialing', etc.
    current_period_start TEXT,
    current_period_end TEXT,
    cancel_at_period_end INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    updated_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_subscriptions_org_id ON subscriptions(org_id);
CREATE INDEX IF NOT EXISTS idx_subscriptions_stripe_id ON subscriptions(stripe_subscription_id);

-- =============================================================================
-- Payment methods
-- =============================================================================

CREATE TABLE IF NOT EXISTS payment_methods (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_payment_method_id TEXT UNIQUE,
    card_brand TEXT,
    card_last4 TEXT,
    card_exp_month INTEGER,
    card_exp_year INTEGER,
    is_default INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_payment_methods_org_id ON payment_methods(org_id);

-- =============================================================================
-- Invoices
-- =============================================================================

CREATE TABLE IF NOT EXISTS invoices (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_invoice_id TEXT UNIQUE,
    number TEXT,
    amount_due BIGINT,                      -- cents
    amount_paid BIGINT,                     -- cents
    currency TEXT DEFAULT 'usd',
    status TEXT,                            -- 'draft', 'open', 'paid', 'void', 'uncollectible'
    period_start TEXT,
    period_end TEXT,
    pdf_url TEXT,
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_invoices_org_id ON invoices(org_id);
CREATE INDEX IF NOT EXISTS idx_invoices_stripe_id ON invoices(stripe_invoice_id);

-- =============================================================================
-- Managed executors
-- =============================================================================

CREATE TABLE IF NOT EXISTS managed_executors (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    machine_class TEXT,
    os TEXT,
    region TEXT,
    name TEXT,
    status TEXT NOT NULL DEFAULT 'provisioning',  -- 'provisioning', 'running', 'stopped', 'terminated', 'error'
    provisioned_at TEXT,
    terminated_at TEXT,
    hourly_rate_cents BIGINT,
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    updated_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_managed_executors_org_id ON managed_executors(org_id);
CREATE INDEX IF NOT EXISTS idx_managed_executors_status ON managed_executors(status);

-- =============================================================================
-- Executor usage records
-- =============================================================================

CREATE TABLE IF NOT EXISTS executor_usage_records (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    executor_id TEXT NOT NULL REFERENCES managed_executors(id) ON DELETE CASCADE,
    period_start TEXT NOT NULL,
    period_end TEXT,
    duration_seconds BIGINT,
    reported_to_stripe INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    stripe_usage_record_id TEXT,
    created_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_executor_usage_org_id ON executor_usage_records(org_id);
CREATE INDEX IF NOT EXISTS idx_executor_usage_executor_id ON executor_usage_records(executor_id);
