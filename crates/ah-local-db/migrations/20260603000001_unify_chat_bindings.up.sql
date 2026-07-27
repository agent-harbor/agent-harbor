-- M6 unification (Telegram-Chat initiative): rename
-- `telegram_user_bindings` to `chat_user_bindings`, swap the
-- single-tenant PK on `platform_user_id` for an autoincrement `id` PK,
-- add the `channel_type` discriminator, and replace the column-PK
-- constraint with a partial unique index on
-- `(channel_type, platform_user_id, tenant_id) WHERE revoked_at IS NULL`.
-- Symmetric rename of `start_token_uses.telegram_user_id` →
-- `platform_user_id` so the seen-set is network-agnostic.
--
-- This migration is the spec-correct successor to migration
-- `20260601000002_add_telegram_bindings.up.sql` (which created the
-- single-network table).  An earlier attempt at unification REPLACED
-- migration 20260601000002 in-place (deleted the telegram_bindings file,
-- added a chat_bindings file under the SAME version number), which broke
-- every existing dev/test DB: sqlx detected the checksum mismatch on
-- version 20260601000002 and hung the daemon's startup migration runner
-- against the read-locked WAL/SHM.  Migrations are IMMUTABLE; the right
-- evolution is a new version that performs the rename for both fresh
-- installs (where 20260601000002 just ran, creating telegram_user_bindings)
-- and existing installs (where 20260601000002 had already created
-- telegram_user_bindings months ago).  Either way the post-rename state is
-- identical to the M6 ChatBindingStore's expected schema.
--
-- SQLite does not support ALTER TABLE DROP CONSTRAINT or change-primary-key,
-- so the rename uses the standard "new table + INSERT SELECT + drop old"
-- recipe to swap the PK from a column-level constraint on
-- `platform_user_id` to an autoincrement `id` row identifier while
-- preserving every existing row.

CREATE TABLE chat_user_bindings (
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

INSERT INTO chat_user_bindings (
    channel_type,
    platform_user_id,
    platform_chat_id,
    tenant_id,
    ah_user_id,
    bound_at,
    revoked_at,
    last_seen_at
)
SELECT
    'telegram',
    telegram_user_id,
    telegram_chat_id,
    tenant_id,
    ah_user_id,
    bound_at,
    revoked_at,
    last_seen_at
FROM telegram_user_bindings;

DROP INDEX IF EXISTS idx_telegram_user_bindings_tenant;
DROP INDEX IF EXISTS idx_telegram_user_bindings_ah_user;
DROP TABLE telegram_user_bindings;

CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_tenant
    ON chat_user_bindings(tenant_id);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_ah_user
    ON chat_user_bindings(ah_user_id);
CREATE INDEX IF NOT EXISTS idx_chat_user_bindings_platform_user
    ON chat_user_bindings(channel_type, platform_user_id);

-- Unique-when-active across (channel_type, platform_user_id, tenant_id).
-- Active rows enforce one binding per chat user per tenant; revoked rows
-- are excluded so the user can rebind after a revoke without manual
-- cleanup.  M6 dropped the original column-PK on platform_user_id so the
-- same Telegram account can bind to multiple tenants if the deployment
-- allows it.
CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_user_bindings_unique_active
    ON chat_user_bindings(channel_type, platform_user_id, tenant_id)
    WHERE revoked_at IS NULL;

-- start_token_uses keeps its PK on jti, just renames the platform-user
-- column to be network-agnostic.
ALTER TABLE start_token_uses RENAME COLUMN telegram_user_id TO platform_user_id;
