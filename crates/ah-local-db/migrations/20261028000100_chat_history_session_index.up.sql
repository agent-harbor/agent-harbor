-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The server's session index under tenancy (specs/Fleet-Session-Archive.md §4
-- "Index", "Tenancy and dialect"; milestone FSA5 of
-- milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
--
-- The index of recorded sessions is the encrypted chat history store
-- (specs/Encrypted-Chat-History-Database.md): one sealed `chat_sessions` row
-- per session and its keyed blind-index tokens in `chat_blind_index`. Those
-- tables, with `chat_history_meta` (the store's random salt), used to be
-- created only by `EncryptedChatHistoryStore::ensure_schema` when the store
-- was opened. This migration creates them, in the shape `ensure_schema`
-- creates (columns in the same order, so a database created either way and
-- then migrated has one column order), when they do not exist yet, and adds:
--
-- * `org_id` to `chat_sessions` and `chat_blind_index`: the tenant a row
--   belongs to. Existing rows, and every row a single-user server writes,
--   take tenant zero, the tenant of every single-user server. The session
--   index writes each session under its `sessions.org_id`, and every
--   session-index query names the request's tenant.
-- * `index_source_seq` to `chat_sessions`: for a recorded session's entry,
--   the recording's acknowledged sequence (`recordings_index.acknowledged_seq`)
--   the entry was built from. A recording that moved past it is stale and is
--   indexed again; NULL for every other row (chat sessions, and coding
--   sessions indexed before this migration, which are therefore indexed
--   again from their recordings).
--
-- The daemon-only tables of the store (backfill cursors, sync state, FTS
-- snapshots, the history model's tables) stay with `ensure_schema`: only a
-- single-user server serves them.

CREATE TABLE IF NOT EXISTS chat_history_meta (
    key         TEXT PRIMARY KEY NOT NULL,
    value_blob  BLOB NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS chat_sessions (
    session_id               TEXT PRIMARY KEY NOT NULL,
    session_kind             TEXT NOT NULL DEFAULT 'chat',
    provider                 TEXT NOT NULL,
    profile_name             TEXT NOT NULL DEFAULT 'default',
    account_email            TEXT,
    task_id                  TEXT,
    provider_conversation_id TEXT,
    origin_kind              TEXT NOT NULL,
    surface                  TEXT NOT NULL,
    in_agent_shell           INTEGER NOT NULL DEFAULT 0,
    incognito                INTEGER NOT NULL DEFAULT 0,
    ahr_session_id           TEXT,
    ahr_path                 TEXT,
    turn_count               INTEGER NOT NULL DEFAULT 0,
    uncompressed_bytes       INTEGER NOT NULL DEFAULT 0,
    compressed_bytes         INTEGER NOT NULL DEFAULT 0,
    aead_alg                 TEXT NOT NULL DEFAULT 'aes-256-gcm',
    schema_version           INTEGER NOT NULL DEFAULT 1,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL,
    last_synced_at           TEXT,
    content_hash             BLOB NOT NULL,
    encrypted_summary_blob   BLOB NOT NULL,
    encrypted_payload_blob   BLOB NOT NULL,
    encrypted_source_blob    BLOB,
    source_uncompressed_bytes INTEGER,
    source_compressed_bytes  INTEGER,
    account_key              TEXT
);

CREATE TABLE IF NOT EXISTS chat_blind_index (
    token_hmac   BLOB NOT NULL,
    token_kind   INTEGER NOT NULL,
    session_id   TEXT NOT NULL,
    PRIMARY KEY (token_hmac, token_kind, session_id)
);

CREATE INDEX IF NOT EXISTS idx_chat_blind_index_session
    ON chat_blind_index (session_id);

ALTER TABLE chat_sessions
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';

ALTER TABLE chat_sessions ADD COLUMN index_source_seq INTEGER;

ALTER TABLE chat_blind_index
    ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';

CREATE INDEX idx_chat_sessions_org_updated
    ON chat_sessions (org_id, updated_at DESC);

CREATE INDEX idx_chat_blind_index_org_token
    ON chat_blind_index (org_id, token_kind, token_hmac, session_id);
