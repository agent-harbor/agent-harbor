-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The coding-session index reads a search's candidates in recency order and
-- stops at the cap (specs/Encrypted-Chat-History-Database.md, "The latency
-- target"). A search's statement filters the tenant's `session-history`
-- entries by an `EXISTS` per query word over `history_index_segments` and
-- orders them by `index_updated_at` (most recent first, then the id) with a
-- LIMIT of the cap and one. This index serves that order, so the planner can
-- read entries in recency order and stop at the limit when the words are
-- common, instead of finding every candidate and sorting them. Non-unique,
-- on an existing table: an earlier release writes the table as before
-- (docs/Database-Migrations.md rule 8).

CREATE INDEX idx_conversations_index_recency
    ON conversations (org_id, owner_user_id, source, index_updated_at DESC NULLS LAST, id);
