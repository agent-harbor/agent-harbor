-- M2 (Telegram-Chat initiative) + M6 unification: persistent
-- (channel_type, platform_user_id) → tenant_id, ah_user_id bindings
-- for the deep-link onboarding flow shared across chat platforms.
--
-- Each row records that a chat-network user (Telegram, Slack, Discord,
-- ...) has tapped an onboarding link minted by the AH web UI and
-- successfully consumed the start token via the network-specific
-- `/start <token>` (or equivalent) handler.  Subsequent inbound
-- messages from that platform_user_id route to the bound tenant's
-- agent.
--
-- Two tables land together:
--
--   chat_user_bindings — (channel_type, platform_user_id) is unique
--                        while the binding is active (enforced via the
--                        partial unique index below).  Soft-revocation
--                        via revoked_at; the dispatcher must skip rows
--                        where revoked_at IS NOT NULL.  M6 dropped the
--                        single-tenant primary key on platform_user_id
--                        so the same Telegram account can bind to
--                        multiple tenants if the deployment allows it.
--
--   start_token_uses   — anti-replay seen-set for start-token JTI
--                        values.  Network-agnostic (the JTI is the
--                        unique key; no per-network columns).  Persisting
--                        jti to the DB (rather than relying on in-memory
--                        state) is what lets the M3 multi-process
--                        supervisor reject replays even after a worker
--                        restart.

CREATE TABLE IF NOT EXISTS chat_user_bindings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_type TEXT NOT NULL DEFAULT 'telegram',
    platform_user_id TEXT NOT NULL,
    platform_chat_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    ah_user_id TEXT NOT NULL,
    bound_at TEXT NOT NULL,
    revoked_at TEXT,
    last_seen_at TEXT
);

-- Unique-when-active across (channel_type, platform_user_id,
-- tenant_id).  Multiple bindings to the same tenant are de-duplicated
-- by the upsert; multiple bindings of the same platform user across
-- different tenants are allowed.  Revoked rows are excluded so a user
-- can rebind after a revoke without manual cleanup.
CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_user_bindings_unique_active
    ON chat_user_bindings(channel_type, platform_user_id, tenant_id)
    WHERE revoked_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_tenant
    ON chat_user_bindings(tenant_id);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_ah_user
    ON chat_user_bindings(ah_user_id);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_platform_user
    ON chat_user_bindings(channel_type, platform_user_id);

CREATE TABLE IF NOT EXISTS start_token_uses (
    jti TEXT PRIMARY KEY,
    consumed_at TEXT NOT NULL,
    tenant_id TEXT,
    ah_user_id TEXT,
    platform_user_id TEXT
);
