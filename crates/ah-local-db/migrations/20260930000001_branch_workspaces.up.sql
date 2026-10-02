-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- `branch_workspaces`: where a persistent branch's working copy actually is.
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
-- a row here never keeps a resource alive. It also carries no organization
-- column, because a working-copy path is meaningful only on the host that holds
-- it — a branch created on this host, entered on this host.
--
-- `name` is the `--name` a user passed to `ah branch create`; it is the handle
-- `exec`/`enter` resolve after a branch id. The partial unique index makes a
-- live name unique race-safely while letting the name be reused once the branch
-- it named is torn down (`deleted_at` set).

CREATE TABLE branch_workspaces (
    branch_id       TEXT NOT NULL PRIMARY KEY,
    name            TEXT,
    exec_path       TEXT NOT NULL,
    source_path     TEXT NOT NULL,
    provider        TEXT NOT NULL,
    working_copy    TEXT NOT NULL,
    cleanup_token   TEXT,
    task_branch     TEXT,
    created_at      TEXT NOT NULL,
    last_entered_at TEXT,
    deleted_at      TEXT
);

CREATE UNIQUE INDEX idx_branch_workspaces_live_name
    ON branch_workspaces(name) WHERE name IS NOT NULL AND deleted_at IS NULL;
