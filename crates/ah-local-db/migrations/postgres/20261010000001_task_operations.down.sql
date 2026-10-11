-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261010000001_task_operations. The operations of every task are
-- lost; their sessions survive and keep their server-owned operation labels.

DROP INDEX IF EXISTS idx_task_operations_operation;

DROP INDEX IF EXISTS idx_task_operations_bound_session;

DROP INDEX IF EXISTS idx_task_operations_task_status;

DROP TABLE IF EXISTS task_operations;

ALTER TABLE tasks DROP CONSTRAINT IF EXISTS tasks_id_org_id_key;
