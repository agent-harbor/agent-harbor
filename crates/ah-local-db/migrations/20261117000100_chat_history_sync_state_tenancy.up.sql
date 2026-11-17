-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The tenant and the owner of the chat history's sync state
-- (specs/Encrypted-Chat-History-Database.md, Planned Changes "Tenant-scoped
-- history (FSA12)", "Sync state"; milestone FSA12 of
-- milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
--
-- The seven sync-state tables record where each provider account's backfill
-- stands (specs/Chat-History-Sync-State.md). Each row is one member's state:
-- a provider account is imported by a member of a tenant. Until now only
-- `EncryptedChatHistoryStore::ensure_schema` created them, when the store
-- opened. This migration creates each table that does not exist yet, in the
-- shape the store creates (the same column definitions in the same order,
-- so a database created either way has one schema), and adds to each:
--
-- * `org_id`: the tenant. Every existing row, and every row a single-user
--   server writes, belongs to tenant zero, the one tenant of a single-user
--   server.
-- * `owner_user_id`: the member. A single-user server has one member with no
--   platform user id, written as `''`.
--
-- The keys stay as they are: changing a key is not backward compatible
-- (docs/Database-Migrations.md rule 8). A SQLite database therefore holds the
-- sync state of tenant zero's one member only, and the store refuses to open
-- for any other tenant or member here. On PostgreSQL the same version creates
-- the tables with `org_id` and `owner_user_id` leading every key.
--
-- `chat_backfill_cursors` is created with the columns that HBR3 and HBR7
-- added to it later (`ensure_backfill_cursor_schema`), which `ALTER TABLE ..
-- ADD COLUMN` places before the table constraints, so this text and a table
-- the store built step by step have the same columns and constraints.

CREATE TABLE IF NOT EXISTS chat_backfill_cursors (
    provider                      TEXT NOT NULL,
    profile_name                  TEXT NOT NULL,
    high_watermark_conv_id        TEXT,
    oldest_backfilled_conv_id     TEXT,
    backfill_complete             INTEGER NOT NULL DEFAULT 0,
    total_synced_conversations    INTEGER NOT NULL DEFAULT 0,
    consecutive_failures          INTEGER NOT NULL DEFAULT 0,
    last_error                    TEXT,
    last_sync_started_at          TEXT,
    last_sync_completed_at        TEXT,
    next_eligible_sync_at         TEXT,
    throttled_until TEXT,
    last_outcome TEXT,
    deferred_count INTEGER NOT NULL DEFAULT 0,
    last_outcome_at TEXT,
    last_reason TEXT,
    last_timeout_secs INTEGER,
    last_error_detail TEXT,
    last_success_at TEXT,
    last_account_key TEXT,
    PRIMARY KEY (provider, profile_name)
);

CREATE TABLE IF NOT EXISTS chat_sync_conversations (
    provider                   TEXT NOT NULL,
    account_key                TEXT NOT NULL,
    provider_conversation_id   TEXT NOT NULL,
    remote_created_at          TEXT,
    remote_updated_at          TEXT,
    remote_archived            INTEGER NOT NULL DEFAULT 0,
    encrypted_envelope_blob    BLOB,
    first_listed_at            TEXT,
    last_listed_at             TEXT,
    body_state                 TEXT NOT NULL,
    fetched_remote_updated_at  TEXT,
    fetched_at                 TEXT,
    fetched_turn_count         INTEGER,
    session_id                 TEXT UNIQUE,
    attempts                   INTEGER NOT NULL DEFAULT 0,
    last_error_status          INTEGER,
    last_error_kind            TEXT,
    next_attempt_at            TEXT,
    gone_at                    TEXT,
    PRIMARY KEY (provider, account_key, provider_conversation_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_chat_sync_queue
    ON chat_sync_conversations (provider, account_key, body_state, remote_updated_at DESC);

CREATE TABLE IF NOT EXISTS chat_sync_listings (
    provider                   TEXT NOT NULL,
    account_key                TEXT NOT NULL,
    provider_conversation_id   TEXT NOT NULL,
    profile_name               TEXT NOT NULL,
    account_context            TEXT NOT NULL,
    context_rank               INTEGER NOT NULL,
    last_listed_at             TEXT NOT NULL,
    PRIMARY KEY (provider, account_key, provider_conversation_id, profile_name, account_context),
    FOREIGN KEY (provider, account_key, provider_conversation_id)
        REFERENCES chat_sync_conversations (provider, account_key, provider_conversation_id)
        ON DELETE CASCADE ON UPDATE CASCADE
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS chat_sync_accounts (
    provider                    TEXT NOT NULL,
    account_key                 TEXT NOT NULL,
    account_context             TEXT NOT NULL,
    watermark                   TEXT,
    archived_watermark          TEXT,
    last_listing_started_at     TEXT,
    last_listing_completed_at   TEXT,
    last_complete_listing_count INTEGER,
    listing_trusted             INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (provider, account_key, account_context)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS chat_sync_account_throttle (
    provider                    TEXT NOT NULL,
    account_key                 TEXT NOT NULL,
    throttled_until             TEXT,
    last_outcome                TEXT,
    deferred_count              INTEGER NOT NULL DEFAULT 0,
    updated_at                  TEXT NOT NULL,
    PRIMARY KEY (provider, account_key)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS chat_accounts (
    provider             TEXT NOT NULL,
    account_key          TEXT NOT NULL,
    provider_account_id  TEXT,
    email                TEXT,
    email_reported_at    TEXT,
    first_seen_at        TEXT NOT NULL,
    archived_at          TEXT,
    PRIMARY KEY (provider, account_key),
    CHECK ((archived_at IS NULL AND provider_account_id IS NOT NULL AND account_key = 'id:' || provider_account_id)
        OR (archived_at IS NOT NULL AND provider_account_id IS NULL AND account_key GLOB 'archived:[1-9]*'))
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS chat_session_aliases (
    old_session_id             TEXT PRIMARY KEY NOT NULL,
    session_id                 TEXT NOT NULL,
    merged_at                  TEXT NOT NULL
) WITHOUT ROWID;

-- The tenant and the owner, after every earlier column. The text of each
-- statement is the store's (`HISTORY_OWNER_COLUMN_ALTERS` in
-- crates/ah-local-db/src/chat_history.rs), which adds the same columns to a
-- store opened over an unmigrated pool.
ALTER TABLE chat_backfill_cursors
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE chat_backfill_cursors ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT '';

ALTER TABLE chat_sync_conversations
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE chat_sync_conversations ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT '';

ALTER TABLE chat_sync_listings
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE chat_sync_listings ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT '';

ALTER TABLE chat_sync_accounts
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE chat_sync_accounts ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT '';

ALTER TABLE chat_sync_account_throttle
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE chat_sync_account_throttle ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT '';

ALTER TABLE chat_accounts
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE chat_accounts ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT '';

ALTER TABLE chat_session_aliases
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE chat_session_aliases ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT '';
