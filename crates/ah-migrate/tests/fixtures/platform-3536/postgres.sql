-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- M0b platform schema & security foundation — PostgreSQL dialect.
--
-- This is the HOSTED (multi-tenant fleet) dialect of the platform schema in
-- Platform-Commercial.md §6. It mirrors `sqlite.sql` table-for-table; the
-- differences are dialect-mandated only:
--   * timestamps are TIMESTAMPTZ, booleans are BOOLEAN, binary is BYTEA, JSON
--     is JSONB, autoincrement is GENERATED ... AS IDENTITY;
--   * `tenants.id` (and therefore every `org_id` / tenant-FK column) is native
--     `UUID`. This is the CANONICAL tenant identifier shared with the durable-HA
--     schema: `crates/ah-local-db/migrations/postgres/...add_multi_tenant_support`
--     creates `tenants (id UUID PRIMARY KEY ...)`, and on the hosted boot path
--     that migration runs FIRST, so this file MUST agree on the type — a `TEXT`
--     identifier here would (a) be a silent no-op `CREATE TABLE IF NOT EXISTS`
--     against the pre-existing UUID `tenants` table and (b) make every
--     `org_id TEXT REFERENCES tenants(id)` FK fail with
--     `foreign key constraint cannot be implemented` (TEXT -> UUID type
--     mismatch). The org-context GUC value is still bound as a string; the RLS
--     policy casts the UUID column to text for the comparison (see `rls.sql`),
--     so the sqlx `Any` string bind remains backend-portable.
--   * The SQLite dialect (`sqlite.sql`) keeps these columns as TEXT, because
--     SQLite has no native UUID type and stores UUIDs as their TEXT form; only
--     the PostgreSQL path has the durable-HA UUID `tenants` table to agree with.
--
-- This file creates ONLY the schema objects (tables + indexes). RLS, the
-- four-role model, and the org-context GUC live in `rls.sql`, applied after
-- this file so policies attach to existing tables.
--
-- All statements are idempotent so the runner can re-apply.

-- gen_random_uuid is in core since PG 13; the durable-HA `tenants` migration
-- uses it as the `tenants.id` default, so the column inherits that default when
-- the table is created by that migration on the hosted path. This file does not
-- itself depend on generating UUIDs (ids are app-supplied on the platform path).

-- =============================================================================
-- Base org table. On the hosted boot path the durable-HA multi-tenant migration
-- creates this table FIRST with `id UUID PRIMARY KEY`; this CREATE TABLE IF NOT
-- EXISTS therefore no-ops there and the ALTER TABLE statements below converge
-- the live table to the platform's full column shape (billing/plan columns).
-- On the platform-api standalone path (tests) this CREATE TABLE establishes the
-- full shape directly. Either way `id` is UUID — the canonical tenant identifier
-- that every `org_id` FK below references.
-- =============================================================================

CREATE TABLE IF NOT EXISTS tenants (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'active',
    settings JSONB,
    stripe_customer_id TEXT,
    plan TEXT NOT NULL DEFAULT 'free',
    plan_seats_limit INTEGER NOT NULL DEFAULT 2,
    billing_email TEXT,
    trial_ends_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Idempotent convergence: when `tenants` pre-exists from the durable-HA
-- migration, the CREATE above is a no-op, so the platform-owned billing/plan
-- columns must be added explicitly. ADD COLUMN IF NOT EXISTS is a no-op when the
-- durable-HA `platform_schema` migration already added them, and adds any that
-- are missing — so the live table converges to the authoritative platform shape
-- regardless of which migration ran first. (The durable-HA migration already
-- adds stripe_customer_id/plan/plan_seats_limit/billing_email/trial_ends_at; the
-- ADDs here are belt-and-suspenders and keep this schema self-describing.)
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS settings JSONB;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS stripe_customer_id TEXT;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS plan TEXT NOT NULL DEFAULT 'free';
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS plan_seats_limit INTEGER NOT NULL DEFAULT 2;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS billing_email TEXT;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS trial_ends_at TIMESTAMPTZ;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW();

CREATE INDEX IF NOT EXISTS idx_tenants_stripe_customer_id ON tenants(stripe_customer_id);

-- =============================================================================
-- Users (identity hub)
-- =============================================================================

CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    email_verified BOOLEAN NOT NULL DEFAULT FALSE,
    password_hash TEXT,
    name TEXT NOT NULL,
    avatar_url TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);

CREATE TABLE IF NOT EXISTS user_identities (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id),
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    kind TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(issuer, subject)
);

CREATE INDEX IF NOT EXISTS idx_user_identities_user_id ON user_identities(user_id);

CREATE TABLE IF NOT EXISTS passkey_credentials (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id),
    credential_id BYTEA NOT NULL UNIQUE,
    public_key BYTEA NOT NULL,
    sign_count BIGINT NOT NULL DEFAULT 0,
    device_name TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    revoked_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_passkey_credentials_user_id ON passkey_credentials(user_id);

CREATE TABLE IF NOT EXISTS refresh_token_families (
    family_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id),
    current_token_hash TEXT NOT NULL,
    reused BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    revoked_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_refresh_token_families_user_id ON refresh_token_families(user_id);

CREATE TABLE IF NOT EXISTS totp_secrets (
    user_id TEXT PRIMARY KEY REFERENCES users(id),
    secret_encrypted BYTEA NOT NULL,
    confirmed_at TIMESTAMPTZ,
    -- Highest RFC 6238 time-step counter (`unix_seconds / period`) ever accepted
    -- for this secret. A verify only succeeds when the code's matched step is
    -- STRICTLY GREATER than this value, then advances it in the same atomic
    -- UPDATE — so a code observed once cannot be replayed within its ~30s+skew
    -- validity window (RFC 6238 §5.2). NULL until the first successful verify.
    last_used_step BIGINT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS recovery_codes (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id),
    code_hash TEXT NOT NULL,
    used_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_recovery_codes_user_id ON recovery_codes(user_id);

CREATE TABLE IF NOT EXISTS org_sso_configs (
    org_id UUID PRIMARY KEY REFERENCES tenants(id),
    protocol TEXT NOT NULL,
    config_json JSONB NOT NULL,
    secrets_encrypted BYTEA NOT NULL,
    enforce_for_domain BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- The login route `/auth/sso/:provider/...` resolves an org by the `provider_slug`
-- carried inside `config_json` (`load_connection_by_slug`). The slug MUST therefore
-- be GLOBALLY unique: if two orgs shared a slug the lookup would `fetch_optional`
-- an arbitrary matching row and route a login to the WRONG org's config. This
-- expression index on the extracted slug enforces that at the storage layer (a
-- second org saving the same slug fails the unique constraint → the handler maps it
-- to 409). It complements the guarded SELECT-before-write in `save_sso_config`.
CREATE UNIQUE INDEX IF NOT EXISTS idx_org_sso_configs_provider_slug
    ON org_sso_configs ((config_json->>'provider_slug'));

CREATE TABLE IF NOT EXISTS org_verified_domains (
    org_id UUID NOT NULL REFERENCES tenants(id),
    domain TEXT NOT NULL,
    verified_at TIMESTAMPTZ,
    PRIMARY KEY (org_id, domain)
);

CREATE TABLE IF NOT EXISTS auth_transactions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    nonce TEXT,                             -- OIDC id_token nonce (verified at callback)
    state TEXT,
    -- PKCE (RFC 7636) code_verifier minted at START; replayed in the token
    -- exchange at callback. Single-use, bound to this row alongside `state`.
    code_verifier TEXT,
    return_target TEXT,
    consumed_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Server-managed browser cookie sessions (M1). Holds USER IDENTITY ONLY — never
-- an authoritative acting-org/tenant claim (the acting org is resolved per
-- request from org_members). The session id is stored HASHED (SHA-256 of the
-- raw cookie value) so a DB read cannot recover a live cookie. `auth_level`
-- distinguishes pre-auth (anonymous/CSRF-only) from authenticated sessions so a
-- pre-auth id can never be replayed as authenticated. Rotation is implemented as
-- delete-old + insert-new row (new id_hash), so a superseded cookie is dead.
-- NOTE: named `auth_sessions` (not `sessions`) to avoid colliding with the
-- ah-local-db `sessions` table (durable-HA / agent-task sessions) when both
-- schemas are co-applied to one hosted database at server boot.
CREATE TABLE IF NOT EXISTS auth_sessions (
    id_hash TEXT PRIMARY KEY,                -- SHA-256 hex of the raw cookie id
    user_id TEXT REFERENCES users(id) ON DELETE CASCADE,  -- NULL while pre-auth
    auth_level TEXT NOT NULL DEFAULT 'pre_auth',  -- pre_auth | authenticated
    csrf_token TEXT NOT NULL,
    acting_org_id UUID REFERENCES tenants(id) ON DELETE SET NULL,  -- non-authoritative UI hint
    -- Count of FAILED second-factor verifications against this pre-auth session.
    -- The 2FA verify routes increment it on a wrong code and DELETE the session
    -- once it reaches the lockout threshold, forcing the user to restart login —
    -- so a 6-digit TOTP cannot be brute-forced within the pre-auth lifetime.
    failed_2fa_attempts INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_auth_sessions_user_id ON auth_sessions(user_id);

-- Single-use auth tokens for email verification and password reset (M1). Tokens
-- are stored HASHED (SHA-256 hex) and are single-use (consumed_at). Kept SEPARATE
-- from `invitations` (org member invites) because these are user-scoped account
-- tokens, not org invitations. `purpose` discriminates the flows.
CREATE TABLE IF NOT EXISTS auth_tokens (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    purpose TEXT NOT NULL,                   -- email_verification | password_reset
    token_hash TEXT NOT NULL UNIQUE,         -- SHA-256 hex of the raw token
    consumed_at TIMESTAMPTZ,                 -- single-use; replay rejected once set
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_auth_tokens_user_id ON auth_tokens(user_id);

-- Refresh-token rotation state: the current (live) token hash per family, plus
-- the per-token rows needed for reuse detection. The family carries reuse/revoke
-- state; a presented token that is not the family's current hash is replay and
-- revokes the whole family. (Mirrors ah-auth::refresh semantics.) The families
-- table itself is created above (refresh_token_families); this adds the
-- per-issued-token rows.
CREATE TABLE IF NOT EXISTS refresh_tokens (
    token_hash TEXT PRIMARY KEY,             -- SHA-256 hex of the raw refresh token
    family_id TEXT NOT NULL REFERENCES refresh_token_families(family_id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    superseded_at TIMESTAMPTZ,               -- set when rotated away from
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_refresh_tokens_family_id ON refresh_tokens(family_id);

-- =============================================================================
-- Organization membership + invitations
-- =============================================================================

CREATE TABLE IF NOT EXISTS org_members (
    id TEXT PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL DEFAULT 'viewer',    -- owner | billing_admin | operator | viewer
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'removed')),
    invited_by TEXT REFERENCES users(id),
    joined_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- M20 convergence for databases created by the pre-soft-removal schema.  The
-- former blanket UNIQUE(org_id, user_id) prevented a removed member from being
-- re-invited because the historical row still occupied the key.  Keep history,
-- but make uniqueness apply only to the live authority row.
ALTER TABLE org_members
    ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'removed'));
ALTER TABLE org_members DROP CONSTRAINT IF EXISTS org_members_org_id_user_id_key;
CREATE UNIQUE INDEX IF NOT EXISTS one_live_membership_per_org_user
    ON org_members (org_id, user_id) WHERE status = 'active';

CREATE INDEX IF NOT EXISTS idx_org_members_org_id ON org_members(org_id);
CREATE INDEX IF NOT EXISTS idx_org_members_user_id ON org_members(user_id);

CREATE TABLE IF NOT EXISTS invitations (
    id TEXT PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'viewer',
    token_hash TEXT NOT NULL UNIQUE,
    invited_by TEXT NOT NULL REFERENCES users(id),
    expires_at TIMESTAMPTZ NOT NULL,
    accepted_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_invitations_org_id ON invitations(org_id);
CREATE INDEX IF NOT EXISTS idx_invitations_email ON invitations(email);

-- =============================================================================
-- Billing tables — ON DELETE RESTRICT (NOT cascade).
-- =============================================================================

CREATE TABLE IF NOT EXISTS subscriptions (
    id TEXT PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    stripe_subscription_id TEXT NOT NULL UNIQUE,
    stripe_price_id TEXT NOT NULL,
    plan TEXT NOT NULL,
    status TEXT NOT NULL,
    current_period_start TIMESTAMPTZ NOT NULL,
    current_period_end TIMESTAMPTZ NOT NULL,
    cancel_at_period_end BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_subscriptions_org_id ON subscriptions(org_id);

CREATE TABLE IF NOT EXISTS payment_methods (
    id TEXT PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    stripe_payment_method_id TEXT NOT NULL UNIQUE,
    card_brand TEXT,
    card_last4 TEXT,
    card_exp_month INTEGER,
    card_exp_year INTEGER,
    is_default BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_payment_methods_org_id ON payment_methods(org_id);

CREATE TABLE IF NOT EXISTS invoices (
    id TEXT PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    stripe_invoice_id TEXT NOT NULL UNIQUE,
    number TEXT,
    amount_due BIGINT NOT NULL,
    amount_paid BIGINT NOT NULL,
    currency TEXT NOT NULL DEFAULT 'usd',
    status TEXT NOT NULL,
    period_start TIMESTAMPTZ NOT NULL,
    period_end TIMESTAMPTZ NOT NULL,
    pdf_url TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_invoices_org_id ON invoices(org_id);

CREATE TABLE IF NOT EXISTS managed_executors (
    id TEXT PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    machine_class TEXT NOT NULL,
    os TEXT NOT NULL,
    cpu_arch TEXT NOT NULL,
    region TEXT NOT NULL,
    name TEXT,
    status TEXT NOT NULL DEFAULT 'provisioning',
    provisioned_at TIMESTAMPTZ,
    terminated_at TIMESTAMPTZ,
    per_second_rate_micros BIGINT NOT NULL,
    -- M10 auto-stop: the last time a task ran on this host (NULL until the first
    -- task). Idle detection compares COALESCE(last_active_at, provisioned_at,
    -- created_at) against the DB-time idle cutoff.
    last_active_at TIMESTAMPTZ,
    -- M10-G1 audit F1/F2 (over-bill fix): the start of the CURRENT running
    -- interval. Billing must accrue only the time an executor is actually
    -- RUNNING, never the wall clock of a powered-off (stopped/auto-stopped) host.
    -- Set to the provisioning instant on first run, and RESET to NOW() each time a
    -- stopped host is restarted (start_host) — so a stop→restart cycle excludes
    -- the entire stopped gap. The accrual sweep skips status='stopped' rows and
    -- lower-bounds the billable interval at running_since. NULL only on legacy
    -- pre-migration rows, where the sweep falls back to provisioned_at.
    running_since TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- Composite tenant key: a cross-org executor id cannot satisfy a (org_id,id)
    -- FK from another tenant table (§6 "Schema-level tenant integrity").
    UNIQUE(org_id, id)
);
-- Idempotent convergence when managed_executors pre-exists from an earlier run.
ALTER TABLE managed_executors ADD COLUMN IF NOT EXISTS last_active_at TIMESTAMPTZ;
-- M10-G1 runtime billing loop: the high-water mark of executor-seconds already
-- accrued to the immutable usage_ledger for this host. The accrual sweep accrues
-- the interval [max(accrued_through_at, provisioned_at), now) in hour buckets and
-- advances this watermark, so re-runs are idempotent (a no-op past the mark).
ALTER TABLE managed_executors ADD COLUMN IF NOT EXISTS accrued_through_at TIMESTAMPTZ;
-- M10-G1 audit F1/F2 (over-bill fix): the start of the current RUNNING interval.
-- This ADD COLUMN IF NOT EXISTS IS the migration on this repo's embedded-schema
-- boot path (run_migrations re-applies the idempotent schema). See the column
-- comment above for the running-interval rationale.
ALTER TABLE managed_executors ADD COLUMN IF NOT EXISTS running_since TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_managed_executors_org_id ON managed_executors(org_id);
CREATE INDEX IF NOT EXISTS idx_managed_executors_status ON managed_executors(status);

-- M10 auto-stop: one row per task currently (or formerly) running on a managed
-- executor host. A host is "idle" when it has no row with ended_at IS NULL. This
-- is the authoritative active-task signal idle detection reads.
CREATE TABLE IF NOT EXISTS executor_active_tasks (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    executor_id TEXT NOT NULL,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    session_id TEXT,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ended_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_executor_active_tasks_executor ON executor_active_tasks(executor_id);
CREATE INDEX IF NOT EXISTS idx_executor_active_tasks_open ON executor_active_tasks(executor_id, ended_at);

-- =============================================================================
-- Durable instance leases (Durable-Execution-State-and-HA §1).
--
-- Each managed executor host is a durable, cost-bearing cloud resource, so M10
-- backs every host with an instance lease driven by the SAME crash-safe
-- LeaseStore the durable-HA core uses (write-ahead intent, confirm-before-
-- terminal, desired=stopped). This is the platform-schema mirror of
-- `crates/ah-local-db/migrations/.../add_instance_leases` so the shared
-- `ah_local_db::instance_leases::LeaseStore` runs verbatim against the
-- platform-api pool. Columns are TEXT/REAL so the `Any`-driver store binds
-- identically across SQLite and PostgreSQL (matching the durable-HA migration —
-- lease_id/tenant_id/team_id are TEXT, NOT the platform UUID `tenants.id`, and
-- carry no FK to tenants so a host lease can outlive a tenant row during reaping).
-- =============================================================================

CREATE TABLE IF NOT EXISTS instance_leases (
    lease_id            TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL,
    session_id          TEXT,
    session_group_id    TEXT,
    orchestrator        TEXT NOT NULL,
    lease_kind          TEXT NOT NULL,
    state               TEXT NOT NULL,
    desired             TEXT NOT NULL,
    cloud_resource_uri  TEXT,
    vm_id               TEXT,
    executor_id         TEXT,
    region              TEXT,
    team_id             TEXT NOT NULL,
    shard_id            TEXT,
    cost_estimate_usd_per_hr REAL,
    last_seen_at        TEXT,
    attributes          TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_leases_desired_state ON instance_leases(desired, state);
CREATE INDEX IF NOT EXISTS idx_leases_team ON instance_leases(team_id);
CREATE INDEX IF NOT EXISTS idx_leases_executor ON instance_leases(executor_id);

-- =============================================================================
-- Billing durability set (§6).
-- =============================================================================

CREATE TABLE IF NOT EXISTS usage_ledger (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id),
    meter TEXT NOT NULL,
    grain_key TEXT NOT NULL,
    period_start TIMESTAMPTZ NOT NULL,
    period_end TIMESTAMPTZ NOT NULL,
    quantity BIGINT NOT NULL,
    rate_micros_usd BIGINT,
    rate_card_version TEXT NOT NULL,
    currency TEXT NOT NULL DEFAULT 'usd',
    machine_class TEXT,
    os_arch TEXT,
    executor_id TEXT,
    time_grain TEXT NOT NULL DEFAULT 'second',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE(org_id, meter, grain_key)
);

CREATE INDEX IF NOT EXISTS idx_usage_ledger_org_id ON usage_ledger(org_id);

CREATE TABLE IF NOT EXISTS billing_outbox (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    ledger_id BIGINT NOT NULL REFERENCES usage_ledger(id),
    idempotency_key TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL DEFAULT 'pending',
    claim_owner TEXT,
    claim_deadline TIMESTAMPTZ,
    stripe_meter_event_id TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ,
    error_class TEXT,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    reported_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_billing_outbox_state ON billing_outbox(state);

-- usage_ledger and billing_outbox carry org_id transitively (outbox -> ledger),
-- but billing_outbox has no direct org_id column, so it is NOT a tenant-scoped
-- RLS table on its own; it is reached only through usage_ledger which IS
-- RLS-scoped. See rls.sql for the authoritative tenant-table list.

-- =============================================================================
-- Session-Sharing M11 (WS15) — commercial share-metering + tenant policy plane.
-- The OSS server exposes inert seams (metering/enforced-SSO default None); these
-- tables back the commercial backends (src/share_metering.rs, src/share_policy.rs,
-- src/share_sso_gate.rs). Both are tenant-scoped (forced-RLS on org_id); see
-- rls.sql's authoritative tenant-table list.
-- =============================================================================

-- Concurrency accounting for external share opens: one row per DISTINCT
-- currently-open participant of a session. The row count for a (session, class)
-- IS the live concurrency of that class; ON CONFLICT DO NOTHING makes a reopen
-- idempotent (never double-counted).
CREATE TABLE IF NOT EXISTS share_participants (
    org_id UUID NOT NULL REFERENCES tenants(id),
    session_id TEXT NOT NULL,
    class TEXT NOT NULL,                     -- viewer | driver
    participant_key TEXT NOT NULL,           -- grantee id, or 'anon:{grant_id}'
    grant_id TEXT NOT NULL,
    opened_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    over_cap INTEGER NOT NULL DEFAULT 0,     -- 1 iff this open exceeded the tier cap
    PRIMARY KEY (org_id, session_id, class, participant_key)
);

CREATE INDEX IF NOT EXISTS idx_share_participants_session
    ON share_participants(org_id, session_id, class);

-- Per-tenant share_policy overlay: the tenant's OWN scope ceiling (layered above
-- the operator `sharing.max-scope`), the Anyone-with-link opt-in, and an optional
-- forced max link TTL.
CREATE TABLE IF NOT EXISTS tenant_share_policy (
    org_id UUID PRIMARY KEY REFERENCES tenants(id),
    max_scope TEXT NOT NULL,                 -- org_members | signed_in | anyone_with_link
    allow_anyone_with_link INTEGER NOT NULL DEFAULT 0,
    forced_ttl_secs INTEGER,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Entitlement-snapshot read model — a bounded-freshness CACHE of ah-billing's
-- authoritative state (the spec: "a cache of billing's truth, never a second
-- authority"). To let the platform reuse ah-billing's canonical upsert/read
-- primitives VERBATIM (ah_billing::entitlement::{record,load}_entitlement_snapshot —
-- which bind `org_id` + the freshness timestamps as TEXT and never write
-- seats_limit), the columns mirror ah-billing's own schema: `org_id` is TEXT
-- (no UUID FK — a read-model cache row may be projected independently of the
-- tenant row's lifecycle), the freshness instants are TEXT (ISO-8601), and
-- `projection_version` is the monotonic per-org version. `seats_limit` is the
-- platform's extra column, DEFAULT 0 so the ah-billing upsert (which omits it)
-- applies cleanly; the projection inbox fills it from the payload when present.
-- The RLS policy compares `org_id::text = current_org_id()`, so a TEXT org_id is
-- fully tenant-scoped (text::text = text).
CREATE TABLE IF NOT EXISTS entitlement_snapshots (
    org_id TEXT PRIMARY KEY,
    plan TEXT NOT NULL,
    seats_limit INTEGER NOT NULL DEFAULT 0,
    dunning_state TEXT NOT NULL,
    projection_version BIGINT NOT NULL,
    source_updated_at TEXT NOT NULL,
    last_synced_at TEXT NOT NULL,
    stale_after TEXT NOT NULL
);

-- Per-Extra (per-SKU) entitlement read model (PM1) — the SKU-scoped sibling of
-- entitlement_snapshots. One row per (org, Extra SKU) records whether the org is
-- entitled to a paid Extra (Extras.md #pricing). It reuses ah-billing's canonical
-- upsert/read primitives VERBATIM (ah_billing::extra_entitlement::{record,load}_
-- extra_entitlement), so, exactly like entitlement_snapshots, `org_id` is TEXT (no
-- UUID FK — a read-model cache row may be projected independently of the tenant
-- row's lifecycle) and the freshness instants are TEXT (ISO-8601). The RLS policy
-- compares `org_id::text = current_org_id()`, so a TEXT org_id is fully
-- tenant-scoped (text::text = text). The agent-harbor client gate (EX9) reads this
-- via `GET /api/v1/orgs/:org/entitlements/:sku`.
CREATE TABLE IF NOT EXISTS extra_entitlements (
    org_id TEXT NOT NULL,
    sku TEXT NOT NULL,
    state TEXT NOT NULL,
    projection_version BIGINT NOT NULL,
    source_updated_at TEXT NOT NULL,
    last_synced_at TEXT NOT NULL,
    stale_after TEXT NOT NULL,
    PRIMARY KEY (org_id, sku)
);

CREATE INDEX IF NOT EXISTS idx_extra_entitlements_org_id ON extra_entitlements(org_id);

-- Projection inbox — authenticated PROJECTION events from ah-billing (NOT raw
-- Stripe events). Deduped on projection_id (PK); the monotonic projection
-- version decides what wins. Mirrors ah-billing's `billing_projection_outbox`
-- shape (TEXT org_id, TEXT payload, TEXT timestamps) so the platform inbox
-- handler binds the `ProjectionEvent` fields directly with no dialect casts and
-- the contract has a single canonical column layout on both sides of the wire.
CREATE TABLE IF NOT EXISTS billing_projection_inbox (
    projection_id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    projection_version BIGINT NOT NULL,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    received_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    applied_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_billing_projection_inbox_org_id ON billing_projection_inbox(org_id);
CREATE UNIQUE INDEX IF NOT EXISTS one_billing_projection_tuple_per_org
    ON billing_projection_inbox (org_id, projection_version);

-- Variable-cost hard-safety enforcement (M20). Amounts are fixed-point
-- micro-USD integers, matching usage_ledger.rate_micros_usd: integer arithmetic
-- keeps the compare-and-reserve predicate exact and portable through sqlx Any.
CREATE TABLE IF NOT EXISTS entitlement_usage_counters (
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    meter TEXT NOT NULL,
    window_start TEXT NOT NULL,
    window_end TEXT NOT NULL,
    consumed BIGINT NOT NULL DEFAULT 0 CHECK (consumed >= 0),
    in_flight BIGINT NOT NULL DEFAULT 0 CHECK (in_flight >= 0),
    soft_limit BIGINT,
    hard_safety_limit BIGINT,
    is_variable_cost BOOLEAN NOT NULL,
    CHECK (NOT is_variable_cost OR hard_safety_limit IS NOT NULL),
    PRIMARY KEY (org_id, meter, window_start)
);

CREATE TABLE IF NOT EXISTS variable_cost_reservations (
    id TEXT PRIMARY KEY,
    org_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    meter TEXT NOT NULL,
    window_start TEXT NOT NULL,
    reserved_amount BIGINT NOT NULL CHECK (reserved_amount > 0),
    committed_amount BIGINT CHECK (
        committed_amount IS NULL OR
        (committed_amount >= 0 AND committed_amount <= reserved_amount)
    ),
    state TEXT NOT NULL DEFAULT 'reserved'
        CHECK (state IN ('reserved', 'committed', 'released', 'expired')),
    lease_expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (org_id, meter, window_start)
        REFERENCES entitlement_usage_counters (org_id, meter, window_start)
);

CREATE INDEX IF NOT EXISTS variable_cost_reservations_live
    ON variable_cost_reservations (org_id, meter, window_start)
    WHERE state = 'reserved';

-- =============================================================================
-- Admin-plane immutable audit log (M12).
--
-- Every operator (admin-plane) action — JIT elevation, cross-tenant read,
-- two-person-approval request/approve/execute — is appended here. The table is
-- deliberately NOT tenant-scoped (it spans operators and, optionally, a target
-- org), so it is NOT in TENANT_SCOPED_TABLES / under tenant RLS; instead it is
-- written by the audited maintenance role and is append-only. Append-only-ness
-- is enforced by a trigger that rejects UPDATE/DELETE (immutability), matching
-- the admin-plane requirement of a "read+write immutable audit log".
-- =============================================================================

CREATE TABLE IF NOT EXISTS admin_audit_log (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- The operator (staff) identity that performed the action.
    operator_id TEXT NOT NULL,
    -- Action verb, e.g. 'elevate', 'read_customers', 'approval_request',
    -- 'approval_approve', 'approval_execute'.
    action TEXT NOT NULL,
    -- The optional target (org id, executor set, etc.), opaque text.
    target TEXT,
    -- The stated reason for elevated / destructive actions (audited).
    reason TEXT,
    -- For two-person-approval rows: the second operator who approved.
    approver_id TEXT,
    -- Free-form JSON detail (e.g. the result count of a read).
    detail JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_admin_audit_log_operator ON admin_audit_log(operator_id);
CREATE INDEX IF NOT EXISTS idx_admin_audit_log_created ON admin_audit_log(created_at);

-- Immutability: reject any UPDATE or DELETE on the audit log so a compromised
-- operator path cannot rewrite history. Append (INSERT) and read (SELECT) only.
CREATE OR REPLACE FUNCTION admin_audit_log_immutable()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'admin_audit_log is append-only (immutable); % is not permitted', TG_OP;
END
$$;

DROP TRIGGER IF EXISTS trg_admin_audit_log_immutable ON admin_audit_log;
CREATE TRIGGER trg_admin_audit_log_immutable
    BEFORE UPDATE OR DELETE ON admin_audit_log
    FOR EACH ROW EXECUTE FUNCTION admin_audit_log_immutable();

-- =============================================================================
-- Two-person approval requests for destructive admin-plane actions (M12).
--
-- The two-person approval gate is only meaningful if it is DURABLE: a
-- process-local map would be lost on restart and invisible to a second replica,
-- so a single operator could trivially bypass it. This table persists the
-- request → approve → execute lifecycle so the no-self-approval, no-double-
-- approve, and no-double-execute invariants hold across replicas and restarts.
-- Transitions are CONDITIONAL UPDATEs (the state guard is in the WHERE clause),
-- so two replicas can never both win the same approve/execute.
--
-- Like `admin_audit_log` this is an OPERATOR-plane table (it spans operators and
-- references a target opaquely), so it is NOT tenant-scoped / NOT in
-- TENANT_SCOPED_TABLES; it is written by the audited maintenance role.
-- =============================================================================

CREATE TABLE IF NOT EXISTS admin_approval_requests (
    -- Opaque request id (e.g. 'apr-...'); the gate the destructive ops consume.
    id TEXT PRIMARY KEY,
    -- Machine-readable DestructiveAction code (see admin_approval::DestructiveAction).
    action TEXT NOT NULL,
    -- The target the action applies to (org id / executor set), opaque text.
    target_ref TEXT NOT NULL,
    -- The operator who REQUESTED the action.
    requested_by TEXT NOT NULL,
    -- The stated reason (audited; required, non-empty).
    reason TEXT NOT NULL,
    -- For the billing-credit class: amount in whole USD (drives the USD-500
    -- threshold rule). NULL for non-credit actions.
    amount_usd BIGINT,
    requested_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- The SECOND operator who approved (NULL until approved; enforced != requester
    -- by the conditional approve UPDATE).
    approver TEXT,
    approved_at TIMESTAMPTZ,
    -- Lifecycle: 'pending' | 'approved' | 'executed' | 'rejected'.
    state TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'approved', 'executed', 'rejected')),
    executed_at TIMESTAMPTZ,
    -- A request can never be self-approved: the approver, when set, must differ
    -- from the requester. Belt-and-braces alongside the conditional UPDATE guard.
    CONSTRAINT admin_approval_no_self_approve
        CHECK (approver IS NULL OR approver <> requested_by)
);

CREATE INDEX IF NOT EXISTS idx_admin_approval_requests_state
    ON admin_approval_requests(state);
CREATE INDEX IF NOT EXISTS idx_admin_approval_requests_action_target
    ON admin_approval_requests(action, target_ref);

-- =============================================================================
-- Organization-deletion saga jobs (M13).
--
-- Deleting an organization is NOT an instant DELETE: it is a durable, multi-step
-- saga that drains active sessions, confirms managed-executor termination,
-- closes billing (cancel subscription + archive the Stripe customer reference),
-- retains the evidence categories that must outlive a tenant (audit/compliance),
-- and only then purges the tenant rows. The DELETE endpoint enqueues one row
-- here and returns its id + status; the status endpoint reports the irreversible
-- cutover point, the retained categories, any operator-action failures, and
-- final completion. The job is crash-safe: each step advances `state` durably so
-- a restart resumes from the last committed step rather than re-running purges.
--
-- `org_id` is intentionally a plain TEXT column (NOT a UUID FK to tenants): the
-- job must survive the tenant row it purges (the terminal `purged`/`completed`
-- record outlives the tenant, mirroring instance_leases which also outlive their
-- tenant during reaping). `retained_categories` / `failures` are JSONB arrays.
-- =============================================================================

CREATE TABLE IF NOT EXISTS org_deletion_jobs (
    id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    org_slug TEXT NOT NULL,
    -- Saga state: queued -> draining_sessions -> terminating_executors ->
    -- closing_billing -> retaining_evidence -> purging -> completed (or failed).
    state TEXT NOT NULL DEFAULT 'queued',
    -- The user (org owner/admin) who requested the deletion (audited).
    requested_by TEXT NOT NULL,
    -- The point of no return: once billing is closed + the tenant is suspended,
    -- the org can no longer be recovered. Recorded as an ISO-8601 timestamp the
    -- moment that cutover is crossed (NULL until then).
    cutover_at TIMESTAMPTZ,
    -- Evidence categories retained past purge (audit logs, billing/usage records
    -- required for compliance). JSONB array of category strings.
    retained_categories JSONB NOT NULL DEFAULT '[]'::jsonb,
    -- Operator-action failures encountered (e.g. a billing close that could not
    -- complete). JSONB array of {step, message} objects. A non-empty array does
    -- NOT block purge of the tenant data; it surfaces what needs operator
    -- follow-up while the irreversible cutover still proceeds.
    failures JSONB NOT NULL DEFAULT '[]'::jsonb,
    completed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_org_deletion_jobs_org_id ON org_deletion_jobs(org_id);
CREATE INDEX IF NOT EXISTS idx_org_deletion_jobs_state ON org_deletion_jobs(state);
