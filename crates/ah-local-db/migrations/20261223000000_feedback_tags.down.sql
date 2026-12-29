-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261223000000_feedback_tags.

ALTER TABLE feedback_requests DROP COLUMN tags;
