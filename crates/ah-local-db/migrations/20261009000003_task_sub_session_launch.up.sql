-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The launch envelope a task's creator declared for every sub-session the
-- task's loop spawns (`CreateTaskRequest.subSessionLaunch`, the JSON
-- `SubSessionLaunchEnvelope`): sandbox, home isolation, accounts per slot,
-- supervisor channel.
--
-- Stored on the task row rather than only in the daemon's memory because the
-- executor applies it to every sub-session it launches for the task, and a
-- daemon restart must not turn "sandbox on" into the launcher defaults. NULL
-- on a task that declared no envelope (and on tasks created before this
-- migration, none of which could have declared one durably).

ALTER TABLE tasks ADD COLUMN sub_session_launch TEXT;
