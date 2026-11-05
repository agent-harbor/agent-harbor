-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model. A local task manager records its workspace-removal
-- obligations here; the hosted server never prepares such workspaces, so the
-- table is empty there and carries no tenant column.

CREATE TABLE session_workspace_cleanups (
    session_id    text NOT NULL,
    provider      text NOT NULL,
    working_copy  text NOT NULL,
    cleanup_token text NOT NULL,
    exec_path     text NOT NULL,
    recorded_at   text NOT NULL,
    CONSTRAINT session_workspace_cleanups_pkey PRIMARY KEY (session_id)
);
