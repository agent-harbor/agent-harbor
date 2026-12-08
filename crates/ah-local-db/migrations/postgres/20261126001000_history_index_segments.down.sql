-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Restores the unbounded generated vectors of migrations 20261120000100 and
-- 20261125006000.

DROP TABLE IF EXISTS history_index_segments;

ALTER TABLE conversations
    DROP COLUMN IF EXISTS index_agent,
    DROP COLUMN IF EXISTS index_updated_at,
    DROP COLUMN search_vector,
    DROP COLUMN words_vector;

ALTER TABLE conversations
    ADD COLUMN search_vector tsvector GENERATED ALWAYS AS (
        pg_catalog.setweight(
            pg_catalog.to_tsvector('simple'::regconfig, ah_history_unaccent(title)), 'A')
        || pg_catalog.setweight(
            pg_catalog.to_tsvector('simple'::regconfig, ah_history_unaccent(body)), 'D')
    ) STORED,
    ADD COLUMN words_vector tsvector GENERATED ALWAYS AS (
        pg_catalog.setweight(
            pg_catalog.to_tsvector('ah_history_stem'::regconfig, ah_history_words_text(title)),
            'A')
        || pg_catalog.setweight(
            pg_catalog.to_tsvector('ah_history_stem'::regconfig, ah_history_words_text(body)),
            'D')
    ) STORED;

CREATE INDEX idx_conversations_search_vector
    ON conversations USING gin (search_vector);
CREATE INDEX idx_conversations_words_vector
    ON conversations USING gin (words_vector);
