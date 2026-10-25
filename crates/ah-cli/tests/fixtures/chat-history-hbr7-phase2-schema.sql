-- The chat-history schema of an HBR7 phase 2 store (email-keyed accounts,
-- `chat_account_rekeys`, `chat_sync_accounts.provider_user_id`,
-- `chat_backfill_cursors.last_account_email`, the profile-keyed unique index
-- `idx_chat_sessions_provider_conv`): the `sql` of every chat-history object
-- of `sqlite_master`, in creation order, of a store that `ah chat-history
-- status` created with the tree before HBR8 (whose `ensure_schema` is the
-- one of `9ab4047412`), recorded on 2026-10-25. Only `ensure_schema`'s
-- objects are kept; the tables of the numbered migrations are not.
--
-- It is the fixture of the HBR8 rehearsal of the one-time account-key
-- migration (`specs/Chat-History-Account-Key-Migration.md` §11, §9 tests 29
-- and 32 of `specs/Chat-History-Sync-State.md`), which no code of this tree
-- can write any more. It is removed with that rehearsal when the procedure
-- is retired (the migration's §10).
CREATE TABLE chat_history_meta (
                key         TEXT PRIMARY KEY NOT NULL,
                value_blob  BLOB NOT NULL,
                updated_at  TEXT NOT NULL
            );
CREATE TABLE chat_sessions (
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
                encrypted_payload_blob   BLOB NOT NULL
            , encrypted_source_blob BLOB, source_uncompressed_bytes INTEGER, source_compressed_bytes INTEGER);
CREATE UNIQUE INDEX idx_chat_sessions_provider_conv
                ON chat_sessions (provider, profile_name, provider_conversation_id)
                WHERE provider_conversation_id IS NOT NULL;
CREATE INDEX idx_chat_sessions_origin_updated
                ON chat_sessions (origin_kind, updated_at DESC);
CREATE INDEX idx_chat_sessions_provider_updated
                ON chat_sessions (provider, profile_name, updated_at DESC);
CREATE TABLE chat_blind_index (
                token_hmac   BLOB NOT NULL,
                token_kind   INTEGER NOT NULL,
                session_id   TEXT NOT NULL,
                PRIMARY KEY (token_hmac, token_kind, session_id)
            );
CREATE INDEX idx_chat_blind_index_session
                ON chat_blind_index (session_id);
CREATE TABLE chat_fts_snapshots (
                snapshot_id              TEXT PRIMARY KEY NOT NULL,
                covered_up_to_updated_at TEXT NOT NULL,
                session_count            INTEGER NOT NULL,
                encrypted_snapshot_blob  BLOB NOT NULL,
                created_at               TEXT NOT NULL
            );
CREATE TABLE chat_backfill_cursors (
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
                next_eligible_sync_at         TEXT, throttled_until TEXT, last_outcome TEXT, deferred_count INTEGER NOT NULL DEFAULT 0, last_outcome_at TEXT, last_reason TEXT, last_timeout_secs INTEGER, last_error_detail TEXT, last_success_at TEXT, last_account_email TEXT,
                PRIMARY KEY (provider, profile_name)
            );
CREATE INDEX idx_chat_sessions_kind_updated ON chat_sessions (session_kind, updated_at DESC);
CREATE TABLE chat_sync_conversations (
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
CREATE INDEX idx_chat_sync_queue
        ON chat_sync_conversations (provider, account_key, body_state, remote_updated_at DESC);
CREATE TABLE chat_sync_listings (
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
CREATE TABLE chat_sync_accounts (
        provider                    TEXT NOT NULL,
        account_key                 TEXT NOT NULL,
        account_context             TEXT NOT NULL,
        provider_user_id            TEXT,
        watermark                   TEXT,
        archived_watermark          TEXT,
        last_listing_started_at     TEXT,
        last_listing_completed_at   TEXT,
        last_complete_listing_count INTEGER,
        listing_trusted             INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (provider, account_key, account_context)
    ) WITHOUT ROWID;
CREATE TABLE chat_sync_account_throttle (
        provider                    TEXT NOT NULL,
        account_key                 TEXT NOT NULL,
        throttled_until             TEXT,
        last_outcome                TEXT,
        deferred_count              INTEGER NOT NULL DEFAULT 0,
        updated_at                  TEXT NOT NULL,
        PRIMARY KEY (provider, account_key)
    ) WITHOUT ROWID;
CREATE TABLE chat_session_aliases (
        old_session_id             TEXT PRIMARY KEY NOT NULL,
        session_id                 TEXT NOT NULL,
        merged_at                  TEXT NOT NULL
    ) WITHOUT ROWID;
CREATE TABLE chat_account_rekeys (
        provider              TEXT NOT NULL,
        from_account_key      TEXT NOT NULL,
        to_account_key        TEXT NOT NULL,
        provider_user_id      TEXT NOT NULL,
        rekeyed_at            TEXT NOT NULL,
        profile_name          TEXT NOT NULL,
        sessions_moved        INTEGER NOT NULL,
        conversations_moved   INTEGER NOT NULL,
        sessions_merged       INTEGER NOT NULL,
        PRIMARY KEY (provider, from_account_key, rekeyed_at)
    ) WITHOUT ROWID;
