-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The imported-session marker on the session row
-- (specs/Fleet-Session-Archive.md §3 "Sub-agents and forks"; milestone FSA4
-- of milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
--
-- `imported` is 1 for a session registered by `POST /api/v1/sessions/import`
-- and 0 for every other session. `ImportedSessions::insert` sets it in the
-- transaction that writes the session's `imported_sessions` row, and nothing
-- changes it afterwards: a session is imported from its creation or never.
--
-- The server projects a live sub-session's events into its parents and must
-- skip a parent that is imported. The `imported_sessions` row is the full
-- record of the import, but on the hosted platform that table is readable by
-- the request role only, in a signed tenant transaction, while projections
-- also run on the background worker login. Every principal that projects
-- already reads `sessions` (the worker through its cross-organization
-- policy), so the marker lives here and the projection reads it alone.
--
-- Existing imported sessions are marked from their `imported_sessions` rows.

ALTER TABLE sessions ADD COLUMN imported INTEGER NOT NULL DEFAULT 0
    CHECK (imported IN (0, 1));

UPDATE sessions SET imported = 1
 WHERE id IN (SELECT session_id FROM imported_sessions);
