-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The launch envelope a task's creator declared for its sub-sessions. Mirrors
-- the SQLite migration of the same version, which explains the column.
--
-- Nothing here reads or rewrites existing rows: `tasks` is under FORCE ROW
-- LEVEL SECURITY on a converged hosted database, and a multi-tenant deployment
-- refuses a tenant-supplied envelope, so existing rows stay NULL.

ALTER TABLE tasks ADD COLUMN sub_session_launch jsonb;
