-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The SQLite half of the PostgreSQL migration of the same version
-- (docs/Database-Migrations.md rule 4: both backends move together). That
-- migration adds the configurable index features of the history's
-- PostgreSQL content store: the stemmed word vector, the identifier-parts
-- vector, the features an entry was indexed with, and the vocabulary table
-- (specs/Encrypted-Chat-History-Database.md, "Index features are
-- configurable").
--
-- On SQLite the history is SDS3's `history.sqlite`, a separate
-- page-encrypted file whose segment tables `Fts5HistoryStore` creates and
-- rebuilds for its features itself; `daemon.sqlite`, which this directory
-- migrates, gains nothing. The statement is a no-op so that the file has a
-- statement to run.

SELECT 1;
