-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The configurable index features of the history's PostgreSQL content store
-- (specs/Encrypted-Chat-History-Database.md, "The coding-session index moves
-- onto FTS5", its sub-bullets "PostgreSQL", "Index features are
-- configurable" and "Identifier parts"; operator decisions of 2026-11-25).
--
-- * `ah_history_stem`: a text-search configuration that stems words with
--   the Snowball English stemmer and keeps every word (no stop words: the
--   query side drops its own stop words, and a word the stemmer's list would
--   drop must still be found, as FTS5's `porter` tokenizer finds it).
-- * `ah_history_words_text(text)`: the text unaccented, with the separators
--   of identifiers, host names, paths and e-mail addresses turned into
--   spaces, so PostgreSQL's parser splits words where FTS5's `unicode61`
--   does instead of keeping `/srv/data/heron_log.txt` or `ada@example.com`
--   as one lexeme. IMMUTABLE, as a stored generated column needs; it names
--   the functions it calls by schema, as `ah_history_fold` does.
-- * `conversations.words_vector`: the stemmed word vector of the title
--   (weight A) and the body (weight D), with its GIN index. The session
--   index serves word queries from it. `search_vector` (the `simple`
--   vector) stays: the conversation model's search and an earlier release
--   read it.
-- * `conversations.parts_vector`: the identifier parts of a coding
--   session's entry (`identifier-parts`), split by the application before
--   indexing (`ah_local_db::history::identifiers`) and stemmed with the same
--   configuration; NULL without the feature.
-- * `conversations.index_features`: the features an entry was indexed with;
--   an entry indexed with other features than the server's is stale, and the
--   index's catch-up rebuilds it (changing the setting rebuilds the affected
--   index data).
-- * `history_index_words`: the vocabulary of a tenant's coding sessions
--   (`vocabulary-trigrams`), one row per distinct word, with a `pg_trgm` GIN
--   index, for substrings inside words and did-you-mean. Its rows are the
--   tenant's (owner `''`), as a coding session's conversation is. Hosted
--   posture: the forced tenant floor on `org_id`, the request privileges
--   SELECT, INSERT and DELETE, and the RESTRICTIVE owner policy
--   `ah_history_owner` (`owner_user_id = '' OR owner_user_id =
--   current_user_id()`), converged by `ah-migrate`.
--
-- The full-trigram indexes of migration 20261120000100 stay; a server
-- configured without `full-trigrams` does not use them.

DO $ah_history_stem$
DECLARE
    own_schema text := pg_catalog.current_schema();
BEGIN
    EXECUTE pg_catalog.format(
        'CREATE TEXT SEARCH DICTIONARY %I.ah_history_stem_dict '
        '(TEMPLATE = pg_catalog.snowball, Language = english)',
        own_schema);
    EXECUTE pg_catalog.format(
        'CREATE TEXT SEARCH CONFIGURATION %I.ah_history_stem (COPY = pg_catalog.simple)',
        own_schema);
    EXECUTE pg_catalog.format(
        'ALTER TEXT SEARCH CONFIGURATION %I.ah_history_stem '
        'ALTER MAPPING FOR asciiword, word, numword, asciihword, hword, numhword, '
        'hword_asciipart, hword_part, hword_numpart WITH %I.ah_history_stem_dict',
        own_schema, own_schema);
    EXECUTE pg_catalog.format(
        'CREATE FUNCTION %I.ah_history_words_text(text) RETURNS text '
        'LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE '
        'AS %L',
        own_schema,
        pg_catalog.format(
            'SELECT pg_catalog.translate(%I.ah_history_unaccent($1), %L, %L)',
            own_schema, '._/\:@-', '       '));
END
$ah_history_stem$;

ALTER TABLE conversations
    ADD COLUMN words_vector tsvector GENERATED ALWAYS AS (
        pg_catalog.setweight(
            pg_catalog.to_tsvector('ah_history_stem'::regconfig, ah_history_words_text(title)),
            'A')
        || pg_catalog.setweight(
            pg_catalog.to_tsvector('ah_history_stem'::regconfig, ah_history_words_text(body)),
            'D')
    ) STORED,
    ADD COLUMN parts_vector tsvector,
    ADD COLUMN index_features text;

CREATE INDEX idx_conversations_words_vector
    ON conversations USING gin (words_vector);
CREATE INDEX idx_conversations_parts_vector
    ON conversations USING gin (parts_vector)
    WHERE parts_vector IS NOT NULL;

CREATE TABLE history_index_words (
    org_id        text NOT NULL,
    owner_user_id text NOT NULL DEFAULT '',
    word          text NOT NULL,
    CONSTRAINT history_index_words_pkey PRIMARY KEY (org_id, owner_user_id, word),
    CONSTRAINT history_index_words_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT history_index_words_owner_check CHECK (owner_user_id = '')
);

DO $ah_history_words_trgm$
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
        'CREATE INDEX idx_history_index_words_trgm ON history_index_words '
        'USING gin (word %I.gin_trgm_ops)',
        trgm_schema);
END
$ah_history_words_trgm$;
