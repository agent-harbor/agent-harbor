-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The project materializer a workspace names (specs/Workspace-Repositories.md
-- "Tracked branches"; milestone WA2b of
-- milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org).
--
-- `source_materializer` is the id of the registered materializer
-- (`plain-git`, `reprobuild`, ...) that plans the workspace's membership: the
-- one an authorized principal accepted together with the source and its
-- revision, recorded beside them. NULL means the built-in plain Git
-- materializer, which every enrollment before this column named implicitly.
-- The server looks the id up in its own registry; the column never carries an
-- executable.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column. A build before this migration enrolls rows
-- without it, which keep the plain Git behaviour.
ALTER TABLE workspaces ADD COLUMN source_materializer TEXT;
