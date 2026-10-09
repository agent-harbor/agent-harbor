-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261009000003_feedback_exploration.

ALTER TABLE feedback_requests DROP COLUMN exploration;
