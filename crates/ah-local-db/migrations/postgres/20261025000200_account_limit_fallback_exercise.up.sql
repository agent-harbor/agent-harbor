-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Account-Limits-Dashboard.md § Collector health,
-- "Fallback exercise").
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the table keeps its forced
-- tenant floor on `org_id`, which new columns do not change.

ALTER TABLE account_limit_collector_state ADD COLUMN last_exercise_outcome text;
ALTER TABLE account_limit_collector_state ADD COLUMN last_exercise_at_ms bigint;
ALTER TABLE account_limit_collector_state ADD COLUMN exercise_disagreements bigint NOT NULL DEFAULT 0;
ALTER TABLE account_limit_collector_state ADD COLUMN last_exercise_primary text;
