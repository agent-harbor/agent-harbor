-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261009000002_feedback_relay. SQLite (3.35+) drops a column only
-- once no index names it.

DROP INDEX IF EXISTS idx_feedback_requests_relay_key;

ALTER TABLE feedback_requests DROP COLUMN relay_key;

ALTER TABLE feedback_requests DROP COLUMN relayed_from;
