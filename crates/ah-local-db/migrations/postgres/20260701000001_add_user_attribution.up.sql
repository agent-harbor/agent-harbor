-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Platform-Analytics PM0 PREREQUISITE (session → user attribution).
-- PostgreSQL-flavoured copy of the SQLite migration of the same name; see it for
-- the full rationale. Both add the same nullable TEXT user-attribution columns.
--
-- * tasks.created_by_user_id            — owning platform user (NULL outside an
--                                         authenticated platform context).
-- * feedback_requests.responder_user_id — platform user that answered a feedback
--                                         request (NULL until answered).

ALTER TABLE tasks ADD COLUMN IF NOT EXISTS created_by_user_id TEXT;
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS responder_user_id TEXT;

CREATE INDEX IF NOT EXISTS idx_tasks_created_by_user_id ON tasks(created_by_user_id);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_responder_user_id
    ON feedback_requests(responder_user_id);
