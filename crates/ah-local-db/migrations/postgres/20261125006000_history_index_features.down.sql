-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP TABLE IF EXISTS history_index_words;
DROP INDEX IF EXISTS idx_conversations_parts_vector;
DROP INDEX IF EXISTS idx_conversations_words_vector;
ALTER TABLE conversations
    DROP COLUMN IF EXISTS index_features,
    DROP COLUMN IF EXISTS parts_vector,
    DROP COLUMN IF EXISTS words_vector;
DROP FUNCTION IF EXISTS ah_history_words_text(text);
DROP TEXT SEARCH CONFIGURATION IF EXISTS ah_history_stem;
DROP TEXT SEARCH DICTIONARY IF EXISTS ah_history_stem_dict;
