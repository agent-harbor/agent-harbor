-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The SQLite half of the PostgreSQL migration of the same version
-- (docs/Database-Migrations.md rule 4: both backends move together). That
-- migration adds the index a search's candidates are read by in recency
-- order (specs/Encrypted-Chat-History-Database.md, "The latency target").
-- On SQLite the session index is SDS3's `history.sqlite`, whose
-- `idx_chat_sessions_org_kind_updated` already serves that order;
-- `daemon.sqlite`, which this directory migrates, gains nothing. The
-- statement is a no-op so that the file has a statement to run.

SELECT 1;
