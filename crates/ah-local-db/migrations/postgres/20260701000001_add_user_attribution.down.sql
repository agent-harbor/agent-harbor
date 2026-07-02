-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Revert Platform-Analytics PM0 session → user attribution columns (PostgreSQL).

DROP INDEX IF EXISTS idx_feedback_requests_responder_user_id;
DROP INDEX IF EXISTS idx_tasks_created_by_user_id;

ALTER TABLE feedback_requests DROP COLUMN IF EXISTS responder_user_id;
ALTER TABLE tasks DROP COLUMN IF EXISTS created_by_user_id;
