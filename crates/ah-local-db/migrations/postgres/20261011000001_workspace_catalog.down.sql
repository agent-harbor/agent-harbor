-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261011000001_workspace_catalog. Restoring the global unique name
-- fails when two teams use one name; rename one of them first.

DROP INDEX IF EXISTS idx_workspaces_team_unique_name;
DROP INDEX IF EXISTS idx_workspaces_uid;

ALTER TABLE workspaces DROP CONSTRAINT IF EXISTS workspaces_unenrollment_check;
ALTER TABLE workspaces DROP CONSTRAINT IF EXISTS workspaces_enrollment_check;
ALTER TABLE workspaces DROP CONSTRAINT IF EXISTS workspaces_source_kind_check;
ALTER TABLE workspaces DROP CONSTRAINT IF EXISTS workspaces_enrollment_state_check;

ALTER TABLE workspaces DROP COLUMN unenrolled_at;
ALTER TABLE workspaces DROP COLUMN unenrolled_by;
ALTER TABLE workspaces DROP COLUMN enrolled_at;
ALTER TABLE workspaces DROP COLUMN enrolled_by;
ALTER TABLE workspaces DROP COLUMN source_revision;
ALTER TABLE workspaces DROP COLUMN source_path;
ALTER TABLE workspaces DROP COLUMN source_repository;
ALTER TABLE workspaces DROP COLUMN source_kind;
ALTER TABLE workspaces DROP COLUMN enrollment_state;
ALTER TABLE workspaces DROP COLUMN uid;

CREATE UNIQUE INDEX idx_workspaces_tenant_unique_name ON workspaces USING btree (org_id, name);
ALTER TABLE ONLY workspaces
    ADD CONSTRAINT workspaces_name_key UNIQUE (name);
