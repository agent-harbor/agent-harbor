-- Reverse the M6 unification.  Rebuilds the pre-M6 single-network
-- `telegram_user_bindings` table with its column-level PK on
-- `telegram_user_id`, restores its indexes, and renames
-- `start_token_uses.platform_user_id` back.  Symmetric with the
-- recipe in .up.sql: SQLite has no DROP-CONSTRAINT primitive, so we
-- new-table + INSERT-SELECT + drop the M6 table.  Rows whose
-- `channel_type` is not `'telegram'` cannot be represented in the
-- pre-M6 shape (the column did not exist) — they are dropped on
-- the way down, which is the spec contract for an irreversible
-- structural change.

CREATE TABLE telegram_user_bindings (
    telegram_user_id TEXT PRIMARY KEY,
    telegram_chat_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    ah_user_id TEXT NOT NULL,
    bound_at TEXT NOT NULL,
    revoked_at TEXT,
    last_seen_at TEXT
);

INSERT OR IGNORE INTO telegram_user_bindings (
    telegram_user_id,
    telegram_chat_id,
    tenant_id,
    ah_user_id,
    bound_at,
    revoked_at,
    last_seen_at
)
SELECT
    platform_user_id,
    platform_chat_id,
    tenant_id,
    ah_user_id,
    bound_at,
    revoked_at,
    last_seen_at
FROM chat_user_bindings
WHERE channel_type = 'telegram';

DROP INDEX IF EXISTS idx_chat_user_bindings_unique_active;
DROP INDEX IF EXISTS idx_chat_user_bindings_platform_user;
DROP INDEX IF EXISTS idx_chat_user_bindings_ah_user;
DROP INDEX IF EXISTS idx_chat_user_bindings_tenant;
DROP TABLE chat_user_bindings;

CREATE INDEX IF NOT EXISTS idx_telegram_user_bindings_tenant
    ON telegram_user_bindings(tenant_id);
CREATE INDEX IF NOT EXISTS idx_telegram_user_bindings_ah_user
    ON telegram_user_bindings(ah_user_id);

ALTER TABLE start_token_uses RENAME COLUMN platform_user_id TO telegram_user_id;
