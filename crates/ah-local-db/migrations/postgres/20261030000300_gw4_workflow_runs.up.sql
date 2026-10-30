-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Durable workflow-graph runs (specs/Graph-Workflows.md, "Lowering and
-- durable execution"; milestone GW4). The PostgreSQL half of the SQLite
-- migration of the same version, which explains each column; in short:
--
-- * `workflow_runs`: one row per run, created by a uniqueness-enforced insert
--   on (task, key) and changed only by compare-and-swap on `revision`. The
--   pinned definition and asset bundle are written once by the insert.
-- * `workflow_node_instances`: one row per materialized node instance,
--   written only in the same transaction as a compare-and-swap of its run,
--   so every replica's controller decisions about one run are serialized.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every row belongs to one
-- organization, so `ah-migrate` converges both relations to the forced
-- tenant floor on `org_id` and grants the request role SELECT, INSERT and
-- UPDATE only. Nothing hosted deletes a run; rows go with their task through
-- the cascade, which runs as the referenced table's owner. The progress
-- driver, which advances runs with no client reading them, only LISTS runs
-- with work left (running or blocked) across organizations on the product
-- background login — one SELECT-only policy on `workflow_runs` and a
-- column-level SELECT of only the scan's columns, never the definition,
-- assets or document — and reads and writes everything else on the request
-- login, signed for the run's organization. No worker holds any authority on
-- `workflow_node_instances`.
--
-- `org_id` has the type of `tasks.org_id`, which the composite foreign key
-- requires.

CREATE TABLE workflow_runs (
    org_id            uuid NOT NULL,
    task_id           text NOT NULL,
    run_id            text NOT NULL,
    run_key           text NOT NULL,
    definition_digest text NOT NULL,
    request_digest    text NOT NULL,
    status            text NOT NULL,
    revision          bigint NOT NULL,
    depth             bigint NOT NULL,
    parent_run_id     text,
    definition        text NOT NULL,
    assets            text NOT NULL,
    document          text NOT NULL,
    created_at        text NOT NULL,
    updated_at        text NOT NULL,
    CONSTRAINT workflow_runs_pkey PRIMARY KEY (org_id, task_id, run_id),
    CONSTRAINT workflow_runs_run_key_key UNIQUE (org_id, task_id, run_key),
    CONSTRAINT workflow_runs_task_id_org_id_fkey
        FOREIGN KEY (task_id, org_id) REFERENCES tasks(id, org_id) ON DELETE CASCADE
);

CREATE INDEX idx_workflow_runs_unsettled
    ON workflow_runs USING btree (((org_id)::text), task_id, created_at, run_id)
    WHERE status IN ('running', 'blocked');

CREATE TABLE workflow_node_instances (
    org_id             uuid NOT NULL,
    task_id            text NOT NULL,
    run_id             text NOT NULL,
    instance_id        text NOT NULL,
    node_id            text NOT NULL,
    kind               text NOT NULL,
    parent_instance_id text,
    round              bigint NOT NULL,
    status             text NOT NULL,
    operation_id       text,
    revision           bigint NOT NULL,
    document           text NOT NULL,
    created_at         text NOT NULL,
    updated_at         text NOT NULL,
    CONSTRAINT workflow_node_instances_pkey
        PRIMARY KEY (org_id, task_id, run_id, instance_id),
    CONSTRAINT workflow_node_instances_run_fkey
        FOREIGN KEY (org_id, task_id, run_id)
        REFERENCES workflow_runs(org_id, task_id, run_id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX idx_workflow_node_instances_operation
    ON workflow_node_instances USING btree (org_id, task_id, operation_id)
    WHERE operation_id IS NOT NULL;

CREATE INDEX idx_workflow_node_instances_run
    ON workflow_node_instances USING btree (org_id, task_id, run_id, created_at, instance_id);
