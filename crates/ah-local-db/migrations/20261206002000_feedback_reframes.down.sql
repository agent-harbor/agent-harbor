-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261206002000_feedback_reframes.

ALTER TABLE feedback_requests DROP COLUMN reframes;
