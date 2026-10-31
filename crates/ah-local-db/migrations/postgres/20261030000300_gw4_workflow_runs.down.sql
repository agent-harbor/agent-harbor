-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261030000300_gw4_workflow_runs. Every workflow run and its node
-- instances are lost; the operations they admitted stay as ordinary task
-- operations (scoped to a run id nothing names any more).

DROP INDEX IF EXISTS idx_workflow_node_instances_run;

DROP INDEX IF EXISTS idx_workflow_node_instances_operation;

DROP TABLE IF EXISTS workflow_node_instances;

DROP INDEX IF EXISTS idx_workflow_runs_unsettled;

DROP TABLE IF EXISTS workflow_runs;
