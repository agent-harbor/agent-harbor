-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Fleet-Session-Archive.md §4 "Index", "Tenancy and
-- dialect"; FSA5). On PostgreSQL the tables never existed: the store's
-- `ensure_schema` speaks SQLite, so a PostgreSQL server could not open the
-- store before this migration. Here they are created with their tenant from
-- the start. Integers are `bigint`, the type the SQLite INTEGER values decode
-- to through the `Any` driver; blobs are `bytea`.
--
-- Only recorded sessions are indexed on PostgreSQL (a multi-tenant server
-- does not serve the personal chat history), so every `chat_sessions` row
-- is a session's entry and is deleted with its session.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): `chat_sessions` and
-- `chat_blind_index` hold one organization's rows each, so `ah-migrate`
-- converges both to the forced tenant floor on `org_id`, with the request
-- privileges the index needs (`REQUEST_SIGNED_TENANT_TABLES`). The session
-- index writes and reads them only in the request's signed tenant
-- transaction. `chat_history_meta` holds the store's random salt, no tenant
-- data, and has no tenant column.

CREATE TABLE chat_history_meta (
    key         text NOT NULL,
    value_blob  bytea NOT NULL,
    updated_at  text NOT NULL,
    CONSTRAINT chat_history_meta_pkey PRIMARY KEY (key)
);

CREATE TABLE chat_sessions (
    session_id                text NOT NULL,
    session_kind              text NOT NULL DEFAULT 'chat',
    provider                  text NOT NULL,
    profile_name              text NOT NULL DEFAULT 'default',
    account_email             text,
    task_id                   text,
    provider_conversation_id  text,
    origin_kind               text NOT NULL,
    surface                   text NOT NULL,
    in_agent_shell            bigint NOT NULL DEFAULT 0,
    incognito                 bigint NOT NULL DEFAULT 0,
    ahr_session_id            text,
    ahr_path                  text,
    turn_count                bigint NOT NULL DEFAULT 0,
    uncompressed_bytes        bigint NOT NULL DEFAULT 0,
    compressed_bytes          bigint NOT NULL DEFAULT 0,
    aead_alg                  text NOT NULL DEFAULT 'aes-256-gcm',
    schema_version            bigint NOT NULL DEFAULT 1,
    created_at                text NOT NULL,
    updated_at                text NOT NULL,
    last_synced_at            text,
    content_hash              bytea NOT NULL,
    encrypted_summary_blob    bytea NOT NULL,
    encrypted_payload_blob    bytea NOT NULL,
    encrypted_source_blob     bytea,
    source_uncompressed_bytes bigint,
    source_compressed_bytes   bigint,
    account_key               text,
    org_id                    text NOT NULL,
    index_source_seq          bigint,
    CONSTRAINT chat_sessions_pkey PRIMARY KEY (session_id),
    CONSTRAINT chat_sessions_session_id_fkey FOREIGN KEY (session_id)
        REFERENCES sessions(id) ON DELETE CASCADE,
    CONSTRAINT chat_sessions_org_id_check CHECK (length(org_id) > 0)
);

CREATE INDEX idx_chat_sessions_org_updated
    ON chat_sessions USING btree (org_id, updated_at DESC);

CREATE TABLE chat_blind_index (
    token_hmac  bytea NOT NULL,
    token_kind  bigint NOT NULL,
    session_id  text NOT NULL,
    org_id      text NOT NULL,
    CONSTRAINT chat_blind_index_pkey PRIMARY KEY (token_hmac, token_kind, session_id),
    CONSTRAINT chat_blind_index_session_id_fkey FOREIGN KEY (session_id)
        REFERENCES chat_sessions(session_id) ON DELETE CASCADE,
    CONSTRAINT chat_blind_index_org_id_check CHECK (length(org_id) > 0)
);

CREATE INDEX idx_chat_blind_index_session
    ON chat_blind_index USING btree (session_id);

CREATE INDEX idx_chat_blind_index_org_token
    ON chat_blind_index USING btree (org_id, token_kind, token_hmac, session_id);
