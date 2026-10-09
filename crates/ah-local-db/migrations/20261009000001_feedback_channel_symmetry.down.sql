-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261009000001_feedback_channel_symmetry. SQLite (3.35+) drops a
-- column only once no index names it.

DROP INDEX IF EXISTS idx_feedback_requests_origin_channel;

ALTER TABLE feedback_requests DROP COLUMN channel_delivery;

ALTER TABLE feedback_requests DROP COLUMN origin_channel;

ALTER TABLE feedback_requests DROP COLUMN origin;

ALTER TABLE tasks DROP COLUMN origin;
