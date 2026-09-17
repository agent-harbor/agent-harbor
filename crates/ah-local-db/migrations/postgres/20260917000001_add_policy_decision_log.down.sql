-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback the PostgreSQL twin of Fleet Connect M1. Destructive;
-- development-only.

DROP TRIGGER IF EXISTS policy_decision_log_no_mutation ON policy_decision_log;
DROP FUNCTION IF EXISTS policy_decision_log_append_only();
DROP INDEX IF EXISTS idx_policy_decision_log_actor_window;
DROP INDEX IF EXISTS policy_decision_log_decision_id_uq;
DROP TABLE IF EXISTS policy_decision_log;

DROP TABLE IF EXISTS org_executor_policies;

DROP INDEX IF EXISTS idx_issued_svids_owner;
ALTER TABLE issued_svids DROP COLUMN IF EXISTS owner_user_id;
