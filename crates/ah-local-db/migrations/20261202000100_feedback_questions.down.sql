-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261201000100_feedback_questions.

ALTER TABLE feedback_requests DROP COLUMN questions;
