-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The sessions this server deleted (`DELETE /api/v1/sessions/{id}`), so a
-- deleted session stays deleted on a server with no recordings directory,
-- whose only record of a deletion used to be the marker it writes there
-- (issues/2026-12-05-a-deleted-session-comes-back-on-a-server-without-a-recordings-directory.org).
-- A single-user server writes a row in the transaction that deletes the
-- session's row and its stored events, and reads the table back when it
-- starts. It consults the rows where it would find a session it holds no row
-- for (the legacy lookup by leftover events or snapshots), where it refuses a
-- write that would bring a deleted session back (`410 Gone`), and on an event
-- appended after the deletion. No hosted path reads or writes the table
-- (UNSERVED_TENANT_TABLES in crates/ah-migrate).
-- * `session_id`: the deleted session's id.
-- * `org_id`: the organization that held it.
-- * `deleted_at`: when it was deleted (RFC 3339, UTC).
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no older release reads.
CREATE TABLE session_deletions (
    session_id TEXT NOT NULL PRIMARY KEY,
    org_id TEXT NOT NULL,
    deleted_at TEXT NOT NULL
);
