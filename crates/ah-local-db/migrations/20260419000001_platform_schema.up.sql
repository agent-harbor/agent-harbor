-- M0: Platform schema for commercial features
-- Adds tables for auth, billing, teams, and managed executors.
-- All tables use tenant_id (org_id) referencing the existing tenants table.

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
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
CREATE INDEX IF NOT EXISTS idx_users_oauth ON users(oauth_provider, oauth_provider_id);

-- =============================================================================
-- Refresh tokens
-- =============================================================================

CREATE TABLE IF NOT EXISTS refresh_tokens (
    token_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    issued_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    revoked_at TEXT,
    replaced_by_token_id TEXT REFERENCES refresh_tokens(token_id)
);

CREATE INDEX IF NOT EXISTS idx_refresh_tokens_user_id ON refresh_tokens(user_id);
CREATE INDEX IF NOT EXISTS idx_refresh_tokens_expires_at ON refresh_tokens(expires_at);

-- =============================================================================
-- Organization members (team management)
-- =============================================================================

CREATE TABLE IF NOT EXISTS org_members (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'member',    -- 'owner', 'admin', 'member'
    invited_by TEXT REFERENCES users(id),
    joined_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(org_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_org_members_org_id ON org_members(org_id);
CREATE INDEX IF NOT EXISTS idx_org_members_user_id ON org_members(user_id);

-- =============================================================================
-- Invitations
-- =============================================================================

CREATE TABLE IF NOT EXISTS invitations (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'member',
    token TEXT NOT NULL UNIQUE,
    invited_by TEXT REFERENCES users(id),
    expires_at TEXT NOT NULL,
    accepted_at TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_invitations_org_id ON invitations(org_id);
CREATE INDEX IF NOT EXISTS idx_invitations_email ON invitations(email);
CREATE INDEX IF NOT EXISTS idx_invitations_token ON invitations(token);

-- =============================================================================
-- Subscriptions (Stripe)
-- =============================================================================

CREATE TABLE IF NOT EXISTS subscriptions (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_subscription_id TEXT UNIQUE,
    stripe_price_id TEXT,
    plan TEXT NOT NULL,
    status TEXT NOT NULL,                   -- 'active', 'past_due', 'canceled', 'trialing', etc.
    current_period_start TEXT,
    current_period_end TEXT,
    cancel_at_period_end INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_subscriptions_org_id ON subscriptions(org_id);
CREATE INDEX IF NOT EXISTS idx_subscriptions_stripe_id ON subscriptions(stripe_subscription_id);

-- =============================================================================
-- Payment methods
-- =============================================================================

CREATE TABLE IF NOT EXISTS payment_methods (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_payment_method_id TEXT UNIQUE,
    card_brand TEXT,
    card_last4 TEXT,
    card_exp_month INTEGER,
    card_exp_year INTEGER,
    is_default INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_payment_methods_org_id ON payment_methods(org_id);

-- =============================================================================
-- Invoices
-- =============================================================================

CREATE TABLE IF NOT EXISTS invoices (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stripe_invoice_id TEXT UNIQUE,
    number TEXT,
    amount_due INTEGER,                     -- cents
    amount_paid INTEGER,                    -- cents
    currency TEXT DEFAULT 'usd',
    status TEXT,                            -- 'draft', 'open', 'paid', 'void', 'uncollectible'
    period_start TEXT,
    period_end TEXT,
    pdf_url TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_invoices_org_id ON invoices(org_id);
CREATE INDEX IF NOT EXISTS idx_invoices_stripe_id ON invoices(stripe_invoice_id);

-- =============================================================================
-- Managed executors
-- =============================================================================

CREATE TABLE IF NOT EXISTS managed_executors (
    id TEXT PRIMARY KEY,                    -- UUID
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    machine_class TEXT,
    os TEXT,
    region TEXT,
    name TEXT,
    status TEXT NOT NULL DEFAULT 'provisioning',  -- 'provisioning', 'running', 'stopped', 'terminated', 'error'
    provisioned_at TEXT,
    terminated_at TEXT,
    hourly_rate_cents INTEGER,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_managed_executors_org_id ON managed_executors(org_id);
CREATE INDEX IF NOT EXISTS idx_managed_executors_status ON managed_executors(status);

-- =============================================================================
-- Executor usage records
-- =============================================================================

CREATE TABLE IF NOT EXISTS executor_usage_records (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    executor_id TEXT NOT NULL REFERENCES managed_executors(id) ON DELETE CASCADE,
    period_start TEXT NOT NULL,
    period_end TEXT,
    duration_seconds INTEGER,
    reported_to_stripe INTEGER NOT NULL DEFAULT 0,  -- boolean (0/1)
    stripe_usage_record_id TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_executor_usage_org_id ON executor_usage_records(org_id);
CREATE INDEX IF NOT EXISTS idx_executor_usage_executor_id ON executor_usage_records(executor_id);
