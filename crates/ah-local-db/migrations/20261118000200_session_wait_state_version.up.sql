-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The persisted wait state's row version (specs/Session-Activity-States.md
-- § The wait state is kept per session; milestone M16).
--
-- `version` is raised by every write of a `session_wait_state` row, and
-- after a delete and re-create it is higher than before. A writer that read
-- the row, worked from it and writes it back (the backfill after a replay,
-- the recording maintainer after a fold) writes only while the version is
-- still the one it read: a status change, a re-import's reset or a delete
-- and re-create in between all move it, even when they leave both marks
-- where they were.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one column with a default, on a table that 20261118000100 created
-- in the same release, so no build that writes the table without the column
-- was released.

ALTER TABLE session_wait_state ADD COLUMN version INTEGER NOT NULL DEFAULT 0;
