-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for why the index exists. Here `task_launch_params.org_id` is a
-- `uuid`, so the read's `CAST(org_id AS TEXT)` defeats the
-- `(org_id, session_id)` index on this backend too.
--
-- Hosted posture: an index only. Row-level security and the forced tenant
-- floor of the table are unchanged.
CREATE INDEX idx_task_launch_params_session ON task_launch_params USING btree (session_id);
