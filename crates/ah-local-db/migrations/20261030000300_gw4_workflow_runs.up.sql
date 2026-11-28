-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Durable workflow-graph runs (specs/Graph-Workflows.md, "Lowering and
-- durable execution"; milestone GW4).
--
-- A run executes one pinned workflow definition on a task. Its controller
-- state and its node instances are server state: they live here, beside the
-- task, its sessions and its `task_operations`, and never in the task
-- workspace, which the task's own agents can write (State-Persistence.md: the
-- database is the one source of truth every replica reads and writes).
--
-- `workflow_runs`, one row per run:
--
-- * Creation is a uniqueness-enforced insert on (task, key); `run_id` is the
--   server-derived digest of the same identity.
-- * `definition` and `assets` are the pinned definition (its canonical JSON)
--   and the asset bundle the run executes. They are written by the insert and
--   never changed: a running execution keeps its revision.
-- * Every later write is a compare-and-swap on `revision`, and every write of
--   the run's node instances happens in the same transaction as one, so all
--   the controller's decisions about a run are serialized by its revision on
--   every replica: of two replicas advancing one run exactly one commits each
--   step, and the other re-reads the instances the winner wrote.
-- * `document` is the run record (status, rounds, budgets, blockers, events)
--   as JSON, the shape the REST contract serves minus the definition.
-- * `depth` and `parent_run_id` record the nested-workflow path the run was
--   admitted under.
--
-- `workflow_node_instances`, one row per materialized node instance: the
-- logical node, the loop frames it runs in (its identity is a digest of
-- them), its round, status, operation, input, result and evidence. An
-- instance binds at most one operation (`idx_workflow_node_instances_operation`)
-- and the operation's own key names the instance, so recovery after a crash
-- finds the operation an instance admitted rather than starting another.
--
-- `idx_workflow_runs_unsettled` serves the progress driver's scan of runs a
-- pass has anything to do with (running or blocked) in its keyset order.
--
-- Both tables reference their parent by organization as well as id, so a run
-- belongs to a task of its own organization and an instance to a run of it.

CREATE TABLE workflow_runs (
    org_id            TEXT NOT NULL,
    task_id           TEXT NOT NULL,
    run_id            TEXT NOT NULL,
    run_key           TEXT NOT NULL,
    definition_digest TEXT NOT NULL,
    request_digest    TEXT NOT NULL,
    status            TEXT NOT NULL,
    revision          INTEGER NOT NULL,
    depth             INTEGER NOT NULL,
    parent_run_id     TEXT,
    definition        TEXT NOT NULL,
    assets            TEXT NOT NULL,
    document          TEXT NOT NULL,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    PRIMARY KEY (org_id, task_id, run_id),
    UNIQUE (org_id, task_id, run_key),
    FOREIGN KEY (task_id, org_id) REFERENCES tasks(id, org_id) ON DELETE CASCADE
);

CREATE INDEX idx_workflow_runs_unsettled
    ON workflow_runs(CAST(org_id AS TEXT), task_id, created_at, run_id)
    WHERE status IN ('running', 'blocked');

CREATE TABLE workflow_node_instances (
    org_id             TEXT NOT NULL,
    task_id            TEXT NOT NULL,
    run_id             TEXT NOT NULL,
    instance_id        TEXT NOT NULL,
    node_id            TEXT NOT NULL,
    kind               TEXT NOT NULL,
    parent_instance_id TEXT,
    round              INTEGER NOT NULL,
    status             TEXT NOT NULL,
    operation_id       TEXT,
    revision           INTEGER NOT NULL,
    document           TEXT NOT NULL,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    PRIMARY KEY (org_id, task_id, run_id, instance_id),
    FOREIGN KEY (org_id, task_id, run_id)
        REFERENCES workflow_runs(org_id, task_id, run_id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX idx_workflow_node_instances_operation
    ON workflow_node_instances(org_id, task_id, operation_id)
    WHERE operation_id IS NOT NULL;

CREATE INDEX idx_workflow_node_instances_run
    ON workflow_node_instances(org_id, task_id, run_id, created_at, instance_id);
