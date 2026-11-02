-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The local task manager's workspace-removal obligations
-- (specs/FS-Snapshots/Git-Based-Snapshots.md "Cleanup", "Task session
-- worktrees"). One row per task session whose working copy the task manager
-- prepared (`ah branch create`) and must remove when the session ends. The row
-- is written BEFORE the prepared session is handed to the launcher and deleted
-- only after the removal succeeded, so a task manager that starts after a crash
-- or a daemon restart finds the worktrees its predecessor still owed instead of
-- losing them with its memory. `cleanup_token` and `exec_path` are what
-- `ah agent workspace cleanup` takes; `provider` and `working_copy` are the
-- modes the workspace was prepared with. Local to the machine, so no tenant
-- column.
CREATE TABLE session_workspace_cleanups (
    session_id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    working_copy TEXT NOT NULL,
    cleanup_token TEXT NOT NULL,
    exec_path TEXT NOT NULL,
    recorded_at TEXT NOT NULL
);
