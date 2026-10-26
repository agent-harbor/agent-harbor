-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (SDS7). Replicas sharing this database see one governing
-- set per session, so a read through one replica constrains a switch through
-- another. The column is covered by the table's existing tenant floor and
-- grants.

ALTER TABLE sessions ADD COLUMN governing_data_sources text NOT NULL DEFAULT '[]';
