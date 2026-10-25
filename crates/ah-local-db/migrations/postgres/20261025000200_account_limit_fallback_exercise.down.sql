-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

ALTER TABLE account_limit_collector_state DROP COLUMN last_exercise_primary;
ALTER TABLE account_limit_collector_state DROP COLUMN exercise_disagreements;
ALTER TABLE account_limit_collector_state DROP COLUMN last_exercise_at_ms;
ALTER TABLE account_limit_collector_state DROP COLUMN last_exercise_outcome;
