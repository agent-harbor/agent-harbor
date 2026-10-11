-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261011000001_workspace_catalog: the table returns to its genesis
-- shape and loses the catalog identities and enrollments. Restoring the
-- global `UNIQUE(name)` fails when two teams use one name; such a database
-- cannot be taken back without renaming one of them first.

PRAGMA defer_foreign_keys = ON;

CREATE TABLE workspaces_catalog AS SELECT * FROM workspaces;

DROP TABLE workspaces;

CREATE TABLE workspaces (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    external_id TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000', team_id TEXT,
    UNIQUE(name)
);

INSERT INTO workspaces (id, name, external_id, created_at, org_id, team_id)
SELECT id, name, external_id, created_at, org_id, team_id
  FROM workspaces_catalog;

DROP TABLE workspaces_catalog;

CREATE INDEX idx_workspaces_external_id ON workspaces(org_id, external_id)
    WHERE external_id IS NOT NULL;
CREATE INDEX idx_workspaces_team          ON workspaces(org_id, team_id);
CREATE INDEX idx_workspaces_tenant ON workspaces(org_id);
CREATE INDEX idx_workspaces_tenant_name ON workspaces(org_id, name);
CREATE UNIQUE INDEX idx_workspaces_tenant_unique_name ON workspaces(org_id, name);
