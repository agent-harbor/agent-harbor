-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Session-Analytics M0 FOUNDATION (schema): persist the agent `role` on session
-- records and promote `project_id` out of the `runtime_config` JSON blob into
-- an indexed column. See `specs/Public/Session-Analytics.md`
-- §"Current Reality and Feasibility" (highest-leverage prerequisite 2) and
-- §"Context-size heatmap per project and per agent role".
--
-- * `role`       — the loop-driver session role (startup_agent / planning /
--                  research / implementation / coordinator / reviewer /
--                  supervisor per Long-Horizon-Task-Execution.md §Session
--                  Roles). Today this is a TypeScript-only loop-driver tag,
--                  absent from the queryable schema; the context heatmap
--                  buckets by it, so it must be persisted. NULL when unknown.
-- * `project_id` — previously only reachable inside the `runtime_config` JSON
--                  blob (no queryable join key). Promoted to an indexed column
--                  so the project rollup tier is a real `GROUP BY`. NULL when
--                  the session has no project attribution.
--
-- Dialect note: SQLite dialect, run verbatim against PostgreSQL by
-- `sqlx::migrate!`; a PostgreSQL-flavoured copy is kept in `migrations/postgres/`.

ALTER TABLE sessions ADD COLUMN role TEXT;
ALTER TABLE sessions ADD COLUMN project_id TEXT;

CREATE INDEX IF NOT EXISTS idx_sessions_project_id ON sessions(project_id);
CREATE INDEX IF NOT EXISTS idx_sessions_role ON sessions(role);
