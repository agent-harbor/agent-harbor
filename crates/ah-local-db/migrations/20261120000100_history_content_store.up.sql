-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The SQLite half of the PostgreSQL migration of the same version
-- (docs/Database-Migrations.md rule 4: both backends move together). That
-- migration creates the PostgreSQL content store of the history, the
-- `conversations` and `history_sync_cursors` relations with their tenant and
-- owner (specs/Encrypted-Chat-History-Database.md, Planned Changes
-- "Tenant-scoped history (FSA12)", "The PostgreSQL content store").
--
-- On SQLite the content store is SDS3's `history.sqlite`, a separate
-- page-encrypted file whose schema `Fts5HistoryStore::open` creates; it holds
-- tenant zero's one member only, so it needs neither column. `daemon.sqlite`,
-- which this directory migrates, gains nothing. The statement is a no-op so
-- that the file has a statement to run.

SELECT 1;
