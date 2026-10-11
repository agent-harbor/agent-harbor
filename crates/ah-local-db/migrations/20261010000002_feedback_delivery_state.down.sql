-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_feedback_requests_delivery_backlog;

ALTER TABLE feedback_requests DROP COLUMN delivery_lease_until;

ALTER TABLE feedback_requests DROP COLUMN delivery_state;
