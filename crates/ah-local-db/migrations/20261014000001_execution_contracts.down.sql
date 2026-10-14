-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261014000001_execution_contracts. Every admitted contract is
-- lost; sessions launched afterwards run without one, as before admission.

DROP TRIGGER IF EXISTS execution_contracts_no_delete;

DROP TRIGGER IF EXISTS execution_contracts_no_update;

DROP INDEX IF EXISTS idx_execution_contracts_parent;

DROP INDEX IF EXISTS idx_execution_contracts_session;

DROP INDEX IF EXISTS idx_execution_contracts_task;

DROP INDEX IF EXISTS idx_execution_contracts_idempotency;

DROP TABLE IF EXISTS execution_contracts;
