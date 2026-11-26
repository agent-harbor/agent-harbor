-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The SQLite half of the PostgreSQL migration of the same version
-- (docs/Database-Migrations.md rule 4: both backends move together). That
-- migration indexes the PostgreSQL content store's coding-session entries as
-- rows of bounded text (specs/Encrypted-Chat-History-Database.md,
-- "PostgreSQL indexes segments too"). On SQLite the session index is SDS3's
-- `history.sqlite`, whose segment tables `Fts5HistoryStore` rebuilds for
-- their format itself; `daemon.sqlite`, which this directory migrates, gains
-- nothing. The statement is a no-op so that the file has a statement to run.

SELECT 1;
