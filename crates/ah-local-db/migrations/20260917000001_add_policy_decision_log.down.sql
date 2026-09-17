-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback Fleet Connect M1. Destructive; development-only. Dropping the
-- decision log discards evidence, which is exactly why the forward migration
-- makes the table append-only in the first place.

PRAGMA foreign_keys = OFF;

DROP TRIGGER IF EXISTS policy_decision_log_no_delete;
DROP TRIGGER IF EXISTS policy_decision_log_no_update;
DROP INDEX IF EXISTS idx_policy_decision_log_actor_window;
DROP INDEX IF EXISTS policy_decision_log_decision_id_uq;
DROP TABLE IF EXISTS policy_decision_log;

DROP TABLE IF EXISTS org_executor_policies;

DROP INDEX IF EXISTS idx_issued_svids_owner;
ALTER TABLE issued_svids DROP COLUMN owner_user_id;
