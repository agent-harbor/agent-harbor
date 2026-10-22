-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_policy_decision_log_verb_seq;
ALTER TABLE policy_decision_log DROP COLUMN IF EXISTS detail;
