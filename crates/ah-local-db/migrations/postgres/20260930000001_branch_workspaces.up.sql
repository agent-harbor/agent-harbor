-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- `branch_workspaces`: where a persistent branch's working copy actually is.
-- The PostgreSQL half of the SQLite migration of the same version.
--
-- `ah branch exec <BRANCH> -- CMD` and `ah branch enter <BRANCH>`
-- (specs/Composable-Branch-Agent-Workflow.md) have to answer "which directory
-- is this branch's working copy" for a branch that was created by an earlier
-- process. Nothing durable answered it: the resource-intent ledger records the
-- cleanup obligation (`resource_branches` + `resource_intents`) and therefore
-- the substrate identity, not a filesystem path, and for the ZFS provider the
-- path cannot be derived from the identity either — the clone mountpoint is
-- joined with the source directory's path relative to its dataset mountpoint,
-- which is persisted nowhere.
--
-- So the locator is recorded at create time. This relation is a *locator*, not
-- an obligation: cleanup authority stays entirely with `resource_intents`, and
-- a row here never keeps a resource alive.
--
-- It deliberately carries no organization column and is therefore NOT one of
-- the hosted forced-RLS tenant relations: a working-copy path is meaningful
-- only on the host whose filesystem holds it, so the relation is written and
-- read by the local CLI, exactly like `hook_consents`. A hosted deployment gets
-- the table for schema parity between the two backends (rule 4 of
-- docs/Database-Migrations.md) and writes no rows to it.

CREATE TABLE branch_workspaces (
    branch_id       text NOT NULL PRIMARY KEY,
    name            text,
    exec_path       text NOT NULL,
    source_path     text NOT NULL,
    provider        text NOT NULL,
    working_copy    text NOT NULL,
    cleanup_token   text,
    task_branch     text,
    created_at      text NOT NULL,
    last_entered_at text,
    deleted_at      text
);

CREATE UNIQUE INDEX idx_branch_workspaces_live_name
    ON branch_workspaces(name) WHERE name IS NOT NULL AND deleted_at IS NULL;
