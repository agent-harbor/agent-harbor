-- M2 (Telegram-Chat initiative): persistent (telegram_user_id → tenant_id, ah_user_id)
-- bindings for the shared platform-bot deep-link onboarding flow.
--
-- Each row records that a Telegram user has tapped a `t.me/<bot>?start=<token>`
-- link minted by the AH web UI and successfully consumed the start token via
-- `/start <token>`.  Subsequent inbound messages from that telegram_user_id
-- route to the bound tenant's agent.
--
-- Two tables land together:
--
--   telegram_user_bindings — primary key is telegram_user_id (a Telegram-side
--                            integer rendered as TEXT for cross-backend
--                            portability).  Soft-revocation via revoked_at;
--                            the dispatcher must skip rows where revoked_at
--                            IS NOT NULL.
--
--   start_token_uses       — anti-replay seen-set for start-token JTI values.
--                            Persisting jti to the DB (rather than relying
--                            on in-memory state) is what lets the next M3
--                            multi-process supervisor reject replays even
--                            after a worker restart.

CREATE TABLE IF NOT EXISTS telegram_user_bindings (
    telegram_user_id TEXT PRIMARY KEY,
    telegram_chat_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    ah_user_id TEXT NOT NULL,
    bound_at TEXT NOT NULL,
    revoked_at TEXT,
    last_seen_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_telegram_user_bindings_tenant
    ON telegram_user_bindings(tenant_id);
CREATE INDEX IF NOT EXISTS idx_telegram_user_bindings_ah_user
    ON telegram_user_bindings(ah_user_id);

CREATE TABLE IF NOT EXISTS start_token_uses (
    jti TEXT PRIMARY KEY,
    consumed_at TEXT NOT NULL,
    tenant_id TEXT,
    ah_user_id TEXT,
    telegram_user_id TEXT
);
