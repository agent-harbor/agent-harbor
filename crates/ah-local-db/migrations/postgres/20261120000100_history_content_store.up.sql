-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL content store of the history (FSA12 after SDS3;
-- specs/Encrypted-Chat-History-Database.md, Planned Changes "Tenant-scoped
-- history (FSA12)", "The PostgreSQL content store"; milestone FSA12 of
-- milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
--
-- SDS3 keeps the history of a single-user deployment in `history.sqlite`,
-- searched with FTS5 (`crates/ah-local-db/src/history/fts_store.rs`). This is
-- its PostgreSQL counterpart, searched with PostgreSQL's own full-text search
-- (operator decision 2026-11-17):
--
-- * `conversations`: the columns of SDS3's `conversations` (without `seq`,
--   FTS5's external-content rowid), led by the tenant and the owner, plus
--   `record`, the chat-session record of a row of Agent Harbor's own sources
--   (the counterpart of `history.sqlite`'s `chat_sessions` row; an `AHZ1`
--   zstd frame of its JSON, NULL for an adapter source's conversation), and
--   `search_vector`, a stored `tsvector` of the title (weight A) and the body
--   (weight D) under the `simple` configuration with accents removed, the
--   counterpart of FTS5's `unicode61 remove_diacritics 2`. A coding session's
--   row (`session-history`) belongs to the tenant and is owned by `''`; every
--   other row is one member's, and a CHECK keeps it so.
-- * `history_sync_cursors`: the per-source sync cursors, one member's each.
--
-- The coding sessions' FSA5 index lives on `conversations` too: an entry is
-- the tenant's `session-history` row, with the recording sequence it covers
-- (`index_source_seq`) and the SHA-256 of its payload (`content_hash`, the
-- guard of an append's compare-and-set); a search's candidates come from the
-- same trigram indexes. It replaces the sealed index of migration
-- 20261028000100_chat_history_session_index (`chat_sessions`,
-- `chat_blind_index` and the key salt in `chat_history_meta`). This build
-- no longer reads or writes those tables, but this migration leaves them in
-- place: a migration may not drop a table an earlier release still writes
-- (docs/Database-Migrations.md rule 8; a failed hand-over gives the database
-- back to the previous build). Dropping them needs a flatten. The new
-- entries are derived data: every one is built from its session's recording
-- by the index's catch-up, which finds a session without an entry in the
-- backlog.
--
-- Substring search, the counterpart of FTS5's `trigram` table, is `pg_trgm`'s
-- GIN operator class over the folded title and body. `pg_trgm` and
-- `unaccent` are contrib extensions shipped with PostgreSQL and trusted since
-- PostgreSQL 13, so a migration login with CREATE on the database installs
-- them; every PostgreSQL deployment that serves the content store must
-- provide them.
--
-- `unaccent(text)` is STABLE (it looks its dictionary up through the search
-- path), and a stored generated column and an expression index need an
-- IMMUTABLE function. `ah_history_unaccent` wraps it with the dictionary
-- named by its schema, and `ah_history_fold` lowercases that; both are
-- created in the current schema, naming the extension's schema explicitly,
-- so neither depends on the caller's search path
-- (https://www.postgresql.org/docs/current/unaccent.html,
-- https://www.postgresql.org/docs/current/pgtrgm.html).
--
-- The tenant column is a constant within a tenant's own database and is not
-- part of the GIN or trigram indexes (the spec's "`org_id` in a tenant's own
-- database").
--
-- Hosted posture (specs/Hosted-Tenant-Isolation.md, "Planned: tenant-scoped
-- history (FSA12)"): `ah-migrate` converges both relations to the forced
-- tenant floor on `org_id` with the request privileges SELECT, INSERT,
-- UPDATE and DELETE, and the RESTRICTIVE owner policy `ah_history_owner` for
-- the request role: on `conversations`
-- `owner_user_id = '' OR owner_user_id = current_user_id()`, on
-- `history_sync_cursors` `owner_user_id = current_user_id()`.

CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS unaccent;

DO $ah_history_text$
DECLARE
    unaccent_schema text;
    own_schema text := pg_catalog.current_schema();
BEGIN
    SELECT namespace.nspname INTO unaccent_schema
      FROM pg_catalog.pg_extension extension
      JOIN pg_catalog.pg_namespace namespace ON namespace.oid = extension.extnamespace
     WHERE extension.extname = 'unaccent';
    IF unaccent_schema IS NULL THEN
        RAISE EXCEPTION 'the unaccent extension is not installed';
    END IF;
    EXECUTE pg_catalog.format(
        'CREATE FUNCTION %I.ah_history_unaccent(text) RETURNS text '
        'LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE '
        'AS %L',
        own_schema,
        pg_catalog.format(
            'SELECT %I.unaccent(%L::pg_catalog.regdictionary, $1)',
            unaccent_schema,
            pg_catalog.quote_ident(unaccent_schema) || '.unaccent'));
    EXECUTE pg_catalog.format(
        'CREATE FUNCTION %I.ah_history_fold(text) RETURNS text '
        'LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE '
        'AS %L',
        own_schema,
        pg_catalog.format('SELECT pg_catalog.lower(%I.ah_history_unaccent($1))', own_schema));
END
$ah_history_text$;

CREATE TABLE conversations (
    org_id                   text NOT NULL,
    owner_user_id            text NOT NULL,
    id                       text NOT NULL,
    source                   text NOT NULL,
    partition                text,
    platform                 text NOT NULL,
    platform_conversation_id text,
    unit                     text NOT NULL,
    title                    text NOT NULL,
    participants             text NOT NULL,
    first_activity           text,
    last_activity            text,
    activity                 text NOT NULL,
    message_count            bigint NOT NULL,
    url                      text,
    body                     text NOT NULL,
    payload                  bytea NOT NULL,
    record                   bytea,
    content_hash             bytea,
    index_source_seq         bigint,
    search_vector            tsvector GENERATED ALWAYS AS (
        pg_catalog.setweight(
            pg_catalog.to_tsvector('simple'::regconfig, ah_history_unaccent(title)), 'A')
        || pg_catalog.setweight(
            pg_catalog.to_tsvector('simple'::regconfig, ah_history_unaccent(body)), 'D')
    ) STORED,
    CONSTRAINT conversations_pkey PRIMARY KEY (org_id, owner_user_id, id),
    CONSTRAINT conversations_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT conversations_owner_user_id_check
        CHECK (owner_user_id <> '' OR source = 'session-history'),
    CONSTRAINT conversations_index_check
        CHECK ((content_hash IS NULL AND index_source_seq IS NULL)
               OR (source = 'session-history' AND owner_user_id = ''))
);

CREATE INDEX idx_conversations_scope_activity
    ON conversations (org_id, owner_user_id, source, activity DESC, id);
-- The session index's entries of a tenant, most recently active first.
CREATE INDEX idx_conversations_session_index
    ON conversations (org_id, activity DESC, id)
    WHERE owner_user_id = '' AND source = 'session-history'
      AND index_source_seq IS NOT NULL;
CREATE INDEX idx_conversations_search_vector
    ON conversations USING gin (search_vector);
-- The trigram operator class is named by the schema `pg_trgm` is installed
-- in, which need not be on the search path.
DO $ah_history_trgm$
DECLARE
    trgm_schema text;
BEGIN
    SELECT namespace.nspname INTO trgm_schema
      FROM pg_catalog.pg_extension extension
      JOIN pg_catalog.pg_namespace namespace ON namespace.oid = extension.extnamespace
     WHERE extension.extname = 'pg_trgm';
    IF trgm_schema IS NULL THEN
        RAISE EXCEPTION 'the pg_trgm extension is not installed';
    END IF;
    EXECUTE pg_catalog.format(
        'CREATE INDEX idx_conversations_title_trgm ON conversations '
        'USING gin (ah_history_fold(title) %I.gin_trgm_ops)',
        trgm_schema);
    EXECUTE pg_catalog.format(
        'CREATE INDEX idx_conversations_body_trgm ON conversations '
        'USING gin (ah_history_fold(body) %I.gin_trgm_ops)',
        trgm_schema);
END
$ah_history_trgm$;

CREATE TABLE history_sync_cursors (
    org_id               text NOT NULL,
    owner_user_id        text NOT NULL,
    source               text NOT NULL,
    partition_key        text NOT NULL DEFAULT '',
    position             text,
    complete             bigint NOT NULL DEFAULT 0,
    synced_conversations bigint NOT NULL DEFAULT 0,
    updated_at           text NOT NULL,
    CONSTRAINT history_sync_cursors_pkey
        PRIMARY KEY (org_id, owner_user_id, source, partition_key),
    CONSTRAINT history_sync_cursors_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT history_sync_cursors_owner_user_id_check CHECK (owner_user_id <> '')
);

