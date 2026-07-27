-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Platform-Analytics PM0 PREREQUISITE (session → user attribution).
--
-- Sessions/tasks/feedback carry only `tenant_id`/`org_id` today; nothing links a
-- unit of work or a feedback response to an INDIVIDUAL platform user. PM0's
-- per-user metrics (token totals, activity breakdowns, average concurrent
-- sessions, human-response latency attributed to the responder) all hinge on
-- this join key, so it is the unblocker for the whole milestone.
--
-- * tasks.created_by_user_id      — the authenticated platform user that owns
--                                   the task (and therefore its sessions). NULL
--                                   for tasks created outside an authenticated
--                                   platform context (OSS/local use).
-- * feedback_requests.responder_user_id — the platform user that answered a
--                                   feedback request. NULL until answered (and
--                                   for Manager-resolved / expired / withdrawn
--                                   requests that no human answered). Lets the
--                                   human-response-time rollup group latency by
--                                   the RESPONDING user, not the task owner.
--
-- Dialect note: SQLite dialect, run verbatim against PostgreSQL by
-- `sqlx::migrate!`; a PostgreSQL-flavoured copy is kept in `migrations/postgres/`.

ALTER TABLE tasks ADD COLUMN created_by_user_id TEXT;
ALTER TABLE feedback_requests ADD COLUMN responder_user_id TEXT;

CREATE INDEX IF NOT EXISTS idx_tasks_created_by_user_id ON tasks(created_by_user_id);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_responder_user_id
    ON feedback_requests(responder_user_id);
