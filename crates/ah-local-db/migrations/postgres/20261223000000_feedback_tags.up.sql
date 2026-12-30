-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- A feedback request carries free-form tags. Mirrors the SQLite migration of
-- the same version, which explains the column.
--
-- A constant default is recorded in the catalog, so this neither reads nor
-- rewrites existing rows (the relation is under FORCE ROW LEVEL SECURITY on a
-- converged hosted database); every existing request reads `[]`.

ALTER TABLE feedback_requests ADD COLUMN tags jsonb NOT NULL DEFAULT '[]'::jsonb;
