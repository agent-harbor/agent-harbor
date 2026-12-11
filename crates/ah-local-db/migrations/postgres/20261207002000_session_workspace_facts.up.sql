-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the workspace facts of a session's launch, FM2 Spec
-- Changes record 23). The column is covered by the table's existing tenant
-- floor and grants.

ALTER TABLE sessions ADD COLUMN workspace_facts text;
