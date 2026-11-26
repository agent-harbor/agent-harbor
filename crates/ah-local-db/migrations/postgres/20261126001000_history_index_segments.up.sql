-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The coding-session index on the history's PostgreSQL content store indexes
-- an entry as rows of bounded text, and ranks from them
-- (specs/Encrypted-Chat-History-Database.md, "PostgreSQL indexes segments
-- too" and "Search ranks from the index"; operator direction 2026-11-26).
--
-- Why: PostgreSQL refuses a tsvector over 1 MiB
-- (https://www.postgresql.org/docs/current/textsearch-limitations.html).
-- The generated vectors of `conversations` covered a row's whole title and
-- body, so writing a coding session whose text yields a larger vector (an
-- entry holds up to 16 MiB) or a conversation as large failed outright
-- (FSA13's re-run, 2026-11-26: "string is too long for tsvector").
--
-- * `history_index_segments`: one row per text class of each segment of an
--   entry (the SQLite store's word rows, `history::segments`), cut into
--   pieces of at most 64 KiB at whitespace: `class` (0 the URL list,
--   1 observed, 2 authored, 3 created), the piece's text (`body`, secrets
--   blanked, the title in the header's authored row) and its identifier
--   parts (`parts`), a stored stemmed vector over both with a GIN index (word
--   queries, and which classes hold a word), and a `pg_trgm` GIN index over
--   the folded text (substrings). Its rows are the tenant's (owner `''`),
--   deleted with their entry. Hosted posture: the forced tenant floor on
--   `org_id`, the request privileges SELECT, INSERT and DELETE and the
--   RESTRICTIVE owner policy of `conversations`, converged by `ah-migrate`.
-- * `conversations.index_updated_at`, `conversations.index_agent`: the
--   entry's update time and agent, which a search orders and filters by
--   without decoding the record. NULL on an entry written before this
--   migration: the backlog treats it as stale, so the catch-up rebuilds it
--   and writes its segment rows.
-- * `conversations.search_vector` and `conversations.words_vector` are
--   generated again over the first 64 Ki characters of the title and the
--   body, so no write fails. The conversation model's search ORs them with
--   `pg_trgm` LIKE over the whole folded title and body, which still finds
--   every word; the session index reads `history_index_segments` instead.
--   They stay because an earlier release reads them (docs/Database-Migrations.md
--   rule 8).

ALTER TABLE conversations
    DROP COLUMN search_vector,
    DROP COLUMN words_vector;

ALTER TABLE conversations
    ADD COLUMN search_vector tsvector GENERATED ALWAYS AS (
        pg_catalog.setweight(
            pg_catalog.to_tsvector('simple'::regconfig,
                ah_history_unaccent(pg_catalog.left(title, 65536))), 'A')
        || pg_catalog.setweight(
            pg_catalog.to_tsvector('simple'::regconfig,
                ah_history_unaccent(pg_catalog.left(body, 65536))), 'D')
    ) STORED,
    ADD COLUMN words_vector tsvector GENERATED ALWAYS AS (
        pg_catalog.setweight(
            pg_catalog.to_tsvector('ah_history_stem'::regconfig,
                ah_history_words_text(pg_catalog.left(title, 65536))), 'A')
        || pg_catalog.setweight(
            pg_catalog.to_tsvector('ah_history_stem'::regconfig,
                ah_history_words_text(pg_catalog.left(body, 65536))), 'D')
    ) STORED,
    ADD COLUMN index_updated_at text,
    ADD COLUMN index_agent text;

CREATE INDEX idx_conversations_search_vector
    ON conversations USING gin (search_vector);
CREATE INDEX idx_conversations_words_vector
    ON conversations USING gin (words_vector);

CREATE TABLE history_index_segments (
    org_id          text NOT NULL,
    owner_user_id   text NOT NULL DEFAULT '',
    conversation_id text NOT NULL,
    row_no          integer NOT NULL,
    class           smallint NOT NULL,
    body            text NOT NULL,
    parts           text NOT NULL DEFAULT '',
    words_vector    tsvector GENERATED ALWAYS AS (
        pg_catalog.to_tsvector('ah_history_stem'::regconfig, ah_history_words_text(body))
        || pg_catalog.to_tsvector('ah_history_stem'::regconfig, ah_history_words_text(parts))
    ) STORED,
    CONSTRAINT history_index_segments_pkey
        PRIMARY KEY (org_id, owner_user_id, conversation_id, row_no),
    CONSTRAINT history_index_segments_entry_fkey
        FOREIGN KEY (org_id, owner_user_id, conversation_id)
        REFERENCES conversations (org_id, owner_user_id, id) ON DELETE CASCADE,
    CONSTRAINT history_index_segments_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT history_index_segments_owner_check CHECK (owner_user_id = ''),
    CONSTRAINT history_index_segments_class_check CHECK (class BETWEEN 0 AND 3),
    CONSTRAINT history_index_segments_body_check CHECK (octet_length(body) <= 65536)
);

CREATE INDEX idx_history_index_segments_words
    ON history_index_segments USING gin (words_vector);

DO $ah_history_segments_trgm$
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
        'CREATE INDEX idx_history_index_segments_trgm ON history_index_segments '
        'USING gin (ah_history_fold(body) %I.gin_trgm_ops)',
        trgm_schema);
END
$ah_history_segments_trgm$;
