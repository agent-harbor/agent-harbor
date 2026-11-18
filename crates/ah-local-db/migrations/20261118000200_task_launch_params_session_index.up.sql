-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- An index for the by-session read of a session's launch parameters
-- (`DbTaskStore::get_by_session`, `TASK_LAUNCH_PARAMS_BY_SESSION_SQL`),
-- which every read of one session runs (specs/REST-Service/API.md
-- `POST /api/v1/llm-proxy/usage`, "The hub answers in time").
--
-- `task_launch_params` was indexed only by `org_id` and `(org_id,
-- session_id)`. The read compares `CAST(org_id AS TEXT)`, which neither index
-- serves, so it scanned the whole table, launch prompts included, once per
-- session read. An index led by `session_id` makes it one index search.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one non-unique index.
CREATE INDEX idx_task_launch_params_session ON task_launch_params (session_id);
